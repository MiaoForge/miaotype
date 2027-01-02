//! Privacy-safe local learning store for correction candidate counting,
//! auto-promotion into the user glossary, and dynamic hotword ranking.
//!
//! Strictly stores only `(mishearing -> target)` pairs, hit counts, and
//! timestamps — NEVER raw transcripts, audio, or window titles.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{
    Conciseness, Config, GlossaryConfig, StyleConfig, upsert_glossary_in_toml_file,
};
use crate::glossary::{is_adoptable_filler, is_safe_auto_alias, is_sensitive_text};

/// Default number of times a `(from -> to)` edit must be observed before
/// automatically promoting it into `glossary.aliases` and `glossary.terms`.
pub const DEFAULT_AUTO_PROMOTE_THRESHOLD: u32 = 2;

const MAX_CANDIDATES: usize = 256;
const MAX_TERM_USAGE: usize = 512;
const MAX_IGNORED_PAIRS: usize = 256;
const MAX_BLOCKED_SOURCES: usize = 256;
const MAX_OBSERVED_EVENTS: usize = 256;

/// Graded aggressiveness for an explicitly adopted filler adaptation.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillerAdaptLevel {
    /// Conservative: only drop stacked sentence-initial fillers and duplicate `我觉得`.
    Light,
    /// Balanced: also drop isolated sentence-initial fillers while keeping mid-sentence pauses.
    Medium,
    /// Stronger: also drop isolated mid-sentence comma-bounded hesitation fillers while keeping
    /// semantic uses, sequential `然后`, quotes, negations, corrections, and unresolved choices.
    Strong,
}

impl FillerAdaptLevel {
    pub fn as_code(self) -> u8 {
        match self {
            Self::Light => 0,
            Self::Medium => 1,
            Self::Strong => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "保守清理",
            Self::Medium => "适中清理",
            Self::Strong => "积极清理",
        }
    }
}

const MAX_SCENE_STATS_SOURCES: usize = 64;
const MAX_SCENE_STATS_TARGETS: usize = 8;
const MAX_SCENE_CONFIRM_COUNT: u32 = 20;

fn is_builtin_scene_key(key: &str) -> bool {
    matches!(key, "general" | "ai_coding" | "linux" | "hardware")
}

/// Optional style adaptation suggestion surfaced in the Learning Center.
/// NEVER takes effect until explicitly adopted by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleSuggestion {
    pub kind: &'static str, // "filler" | "layout"
    pub key: String,
    pub label: String,
    pub count: u32,
    pub reason: String,
    pub scope: String,
    pub adopted: bool,
    pub level: Option<FillerAdaptLevel>,
    pub overridden_by_setting: bool,
    pub override_note: Option<String>,
}

/// Human-readable label for a layout preference statistic key.
pub fn layout_preference_label(key: &str) -> &'static str {
    match key {
        "split_paragraph" => "拆分为多段",
        "merge_paragraph" => "合并为单段",
        "format_list" => "整理为列表",
        "add_quotes" => "补充引号",
        "remove_quotes" => "移除引号",
        _ => "排版调整",
    }
}

/// Outcome of checking whether `(from -> to)` is safe to auto-learn without mutating state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoAliasDecision {
    /// Safe to observe and/or auto-promote.
    Allow,
    /// Already mapped to the exact same canonical target.
    AlreadyMapped,
    /// Rejected (unsafe pair, protected term, existing alias, ignored, or blocked source).
    Reject,
    /// Conflicts with existing pending candidate(s) (same-source multi-target or reverse swap).
    Conflict,
}

/// Result of attempting to record an automatic correction candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordAutoOutcome {
    /// Counted toward `promote_threshold`; `learning.json` should be persisted.
    Recorded,
    /// Reached `promote_threshold` and should be promoted into `glossary`; `learning.json` should be persisted.
    Promoted,
    /// Already mapped to the exact same canonical target; no state changed.
    AlreadyMapped,
    /// Rejected without mutating `LearningStore`.
    Rejected,
    /// Conflicted with existing pending candidate(s); conflict block recorded and should be persisted.
    Conflicted,
}

/// Normalize a term/alias key for case-insensitive conflict detection.
/// Trims outer whitespace, collapses internal whitespace, and lowercases ASCII.
pub fn normalize_learning_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Find normalized source terms participating in same-source multi-target or
/// reverse (`A -> B` and `B -> A`) conflicts within a single edit batch.
pub fn find_intra_batch_conflicts(pairs: &[(String, String)]) -> BTreeSet<String> {
    let mut conflicts = BTreeSet::new();
    for (i, (f1, t1)) in pairs.iter().enumerate() {
        let nf1 = normalize_learning_key(f1);
        let nt1 = normalize_learning_key(t1);
        let t1_trim = t1.trim();
        for (f2, t2) in pairs.iter().skip(i + 1) {
            let nf2 = normalize_learning_key(f2);
            let nt2 = normalize_learning_key(t2);
            let t2_trim = t2.trim();
            if nf1 == nf2 && t1_trim != t2_trim {
                conflicts.insert(nf1.clone());
            } else if nf1 != nt1 && nf1 == nt2 && nt1 == nf2 {
                conflicts.insert(nf1.clone());
                conflicts.insert(nf2);
            }
        }
    }
    conflicts
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateEntry {
    pub from: String,
    pub to: String,
    pub count: u32,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermUsage {
    pub hits: u64,
    pub last_used_ms: u64,
}

/// Maximum number of structured auto-learned alias records kept in `learning.json`.
const MAX_RULES: usize = 512;

/// Origin entry point of an automatic learning record.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningSource {
    /// Edited inside the expanded draft bar and accepted via Copy or Paste.
    DraftEdit,
    /// Observed via post-paste clipboard copy watch.
    ClipboardWatch,
    /// Observed via opt-in Linux AT-SPI2 in-place edit watch.
    AtspiWatch,
    /// Legacy candidate loaded from an older `learning.json` without source metadata.
    LegacyUnknown,
}

impl LearningSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::DraftEdit => "草稿编辑",
            Self::ClipboardWatch => "剪贴板观察",
            Self::AtspiWatch => "原处观察(AT-SPI)",
            Self::LegacyUnknown => "历史未知来源",
        }
    }
}

/// Lifecycle state of an automatic learning rule.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningRuleState {
    /// Observed below threshold; not yet applied to dictation.
    Candidate,
    /// Reached threshold and actively overlaid on top of manual `config.toml`.
    Active,
    /// Frozen due to same-source multi-target, reverse conflict, or manual config conflict.
    Conflict,
    /// Permanently ignored by the user; never auto-learns or revives.
    Ignored,
}

impl LearningRuleState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Candidate => "待确认",
            Self::Active => "已生效",
            Self::Conflict => "已冻结(冲突)",
            Self::Ignored => "已忽略",
        }
    }
}

/// Structured automatic alias record stored strictly separately from manual `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAliasRule {
    pub from: String,
    pub to: String,
    pub source: LearningSource,
    pub state: LearningRuleState,
    pub count: u32,
    /// Legacy monotonic timestamp (never displayed as wall clock time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<u64>,
    /// Wall-clock Unix epoch milliseconds; `None` means unknown (legacy entry).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_unix_ms: Option<u64>,
    /// Short privacy-safe explanation of why this rule was recommended, frozen, or ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Short scope label describing where this rule applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// `false` for ambiguous candidates surfaced for manual confirmation only
    /// (guaranteed NEVER to auto-promote or enter `effective_glossary`).
    #[serde(default = "default_true_bool")]
    pub auto_promotable: bool,
}

fn default_true_bool() -> bool {
    true
}

impl AutoAliasRule {
    pub fn effective_reason(&self) -> &str {
        if let Some(r) = self.reason.as_deref().filter(|s| !s.trim().is_empty()) {
            return r;
        }
        match self.state {
            LearningRuleState::Candidate => "检测到无冲突的拼写或音译修正（未达阈值）",
            LearningRuleState::Active => "跨次无冲突修正，已作为自动叠加规则启用",
            LearningRuleState::Conflict => "存在同源多目标、反向冲突或手动词表冲突，已冻结",
            LearningRuleState::Ignored => "用户已永久忽略，不会再次自动学习或复活",
        }
    }

    pub fn effective_scope(&self) -> &str {
        if let Some(s) = self.scope.as_deref().filter(|s| !s.trim().is_empty()) {
            return s;
        }
        match self.state {
            LearningRuleState::Candidate => "仅候选观察（未生效）",
            LearningRuleState::Active => "全局词表叠加（手动优先）",
            LearningRuleState::Conflict => "已冻结（不生效）",
            LearningRuleState::Ignored => "永久忽略（不生效）",
        }
    }
}

/// Current wall-clock time in Unix epoch milliseconds (for display metadata only).
pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Format an optional Unix epoch ms timestamp as `YYYY-MM-DD HH:MM:SS UTC` (or `"未知"`).
pub fn format_unix_ms_utc(unix_ms: Option<u64>) -> String {
    let Some(ms) = unix_ms.filter(|&v| v > 0) else {
        return "未知".to_owned();
    };
    let total_secs = ms / 1_000;
    let days = (total_secs / 86_400) as i64;
    let sod = total_secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;
    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningStore {
    /// When `true`, automatic observation stops and pending post-paste watches are cleared.
    /// Manual glossary additions remain available.
    #[serde(default)]
    pub paused: bool,
    /// Structured automatic alias records kept strictly separate from manual `config.toml`.
    #[serde(default)]
    pub rules: BTreeMap<String, AutoAliasRule>,
    /// Legacy pending candidate mirror kept for backward compatibility with older readers.
    #[serde(default)]
    pub candidates: BTreeMap<String, CandidateEntry>,
    #[serde(default)]
    pub filler_removals: BTreeMap<String, u32>,
    /// Statistics-only counts of explicit user layout adjustments (never modifies `config.toml`).
    #[serde(default)]
    pub layout_preferences: BTreeMap<String, u32>,
    /// Bounded in-memory opaque event IDs preventing double-counting within one
    /// process lifetime. Never persisted to disk so daemon restarts resetting
    /// `session_id`/`watch_id` cannot swallow new edits.
    #[serde(skip)]
    pub observed_events: Vec<String>,
    /// Explicitly adopted filler cleanup preferences (persisted separately from manual `config.toml`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapted_fillers: BTreeMap<String, FillerAdaptLevel>,
    /// Explicitly adopted layout preferences (persisted separately from manual `config.toml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapted_layouts: Vec<String>,
    #[serde(default)]
    pub term_usage: BTreeMap<String, TermUsage>,
    #[serde(default)]
    pub ignored_pairs: Vec<(String, String)>,
    /// Normalized source terms blocked from automatic learning after observing
    /// a same-source multi-target or reverse conflict (persisted across restarts).
    #[serde(default)]
    pub blocked_sources: Vec<String>,
    /// Bounded long-term per-scene confirmation counters for ambiguous personal pairs:
    /// `norm(from) -> (to -> { built_in_scene_slug -> confirm_count })`.
    /// Strictly limited to the 4 built-in scene keys; ZERO free text, context words,
    /// window names, or hashes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scene_disambig_stats: BTreeMap<String, BTreeMap<String, BTreeMap<String, u32>>>,
}

/// Default local path: `$XDG_DATA_HOME/miaotype/learning.json` or
/// `~/.local/share/miaotype/learning.json`.
pub fn default_learning_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("miaotype").join("learning.json"));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("miaotype")
                .join("learning.json")
        })
}

impl LearningStore {
    /// Execute `f` while holding an exclusive cross-process advisory file lock on a
    /// sidecar lock file adjacent to `path`. Automatically releases the lock when `f` returns.
    pub fn with_file_lock<T, F>(path: &Path, f: F) -> Result<T, String>
    where
        F: FnOnce() -> Result<T, String>,
    {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("create learning dir failed: {e}"))?;
        }
        let lock_path = learning_lock_path(path);
        let mut opts = fs::OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let lock_file = opts
            .open(&lock_path)
            .map_err(|e| format!("open learning lock failed: {e}"))?;
        lock_file
            .lock()
            .map_err(|e| format!("acquire learning lock failed: {e}"))?;
        let res = f();
        drop(lock_file);
        res
    }

    /// Read raw bytes from `path`, returning `Ok(None)` if the file does not exist.
    pub fn read_raw_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("read learning store failed: {err}")),
        }
    }

    /// Parse a `LearningStore` strictly from raw JSON bytes, synchronizing legacy candidates
    /// and stripping any non-allowlisted filler/layout keys injected directly on disk.
    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, String> {
        let mut store: Self = serde_json::from_slice(raw)
            .map_err(|err| format!("parse learning store failed: {err}"))?;
        store.sync_legacy_candidates_into_rules();
        store.sanitize_loaded_adaptations();
        Ok(store)
    }

    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut store: Self = serde_json::from_str(&raw).unwrap_or_default();
        store.sync_legacy_candidates_into_rules();
        store.sanitize_loaded_adaptations();
        store
    }

    fn sanitize_loaded_adaptations(&mut self) {
        self.adapted_fillers.retain(|k, _| is_adoptable_filler(k));
        self.adapted_layouts.retain(|k| {
            matches!(
                k.as_str(),
                "split_paragraph"
                    | "merge_paragraph"
                    | "format_list"
                    | "add_quotes"
                    | "remove_quotes"
            )
        });
        // Sanitize persisted coarse-grained scene confirmation counters strictly.
        let blocked_snapshot: Vec<String> = self
            .blocked_sources
            .iter()
            .map(|s| normalize_learning_key(s))
            .collect();
        let ignored_snapshot: Vec<(String, String)> = self
            .ignored_pairs
            .iter()
            .map(|(f, t)| (normalize_learning_key(f), normalize_learning_key(t)))
            .collect();
        let candidate_pairs: std::collections::BTreeSet<(String, String)> = self
            .rules
            .values()
            .filter(|r| r.state == LearningRuleState::Candidate && !r.auto_promotable)
            .map(|r| (normalize_learning_key(&r.from), r.to.trim().to_owned()))
            .collect();
        self.scene_disambig_stats.retain(|nf, targets| {
            if is_sensitive_text(nf) || blocked_snapshot.iter().any(|s| s == nf) {
                return false;
            }
            targets.retain(|to, scenes| {
                let nt = normalize_learning_key(to);
                if is_sensitive_text(to)
                    || ignored_snapshot.iter().any(|(f, t)| f == nf && t == &nt)
                    || !candidate_pairs.contains(&(nf.clone(), to.clone()))
                {
                    return false;
                }
                scenes.retain(|sk, cnt| is_builtin_scene_key(sk) && *cnt > 0);
                for cnt in scenes.values_mut() {
                    *cnt = (*cnt).min(MAX_SCENE_CONFIRM_COUNT);
                }
                !scenes.is_empty()
            });
            !targets.is_empty()
        });
    }

    /// Strict loader for management commands (CLI / IPC reload): returns `Ok(default)`
    /// only when the file does not exist, and fails closed on I/O or JSON errors so
    /// corrupted data is never silently overwritten.
    pub fn load_or_error(path: &Path) -> Result<Self, String> {
        match Self::read_raw_optional(path)? {
            None => Ok(Self::default()),
            Some(bytes) => Self::from_json_bytes(&bytes),
        }
    }

    /// Populate `rules` for any legacy candidate entries created before P0.4,
    /// marking source as `LegacyUnknown` and wall-clock timestamp as `None` (unknown).
    fn sync_legacy_candidates_into_rules(&mut self) {
        for cand in self.candidates.values() {
            let nf = normalize_learning_key(&cand.from);
            let exists = self
                .rules
                .values()
                .any(|r| normalize_learning_key(&r.from) == nf && r.to == cand.to);
            if !exists {
                let key = candidate_key(&nf, &cand.to);
                self.rules.insert(
                    key,
                    AutoAliasRule {
                        from: cand.from.clone(),
                        to: cand.to.clone(),
                        source: LearningSource::LegacyUnknown,
                        state: LearningRuleState::Candidate,
                        count: cand.count,
                        last_seen_ms: Some(cand.last_seen_ms),
                        last_seen_unix_ms: None,
                        reason: Some("历史候选记录（旧版迁移）".to_owned()),
                        scope: Some("仅候选观察（未生效）".to_owned()),
                        auto_promotable: true,
                    },
                );
            }
        }
    }

    /// Overlay active, non-conflicting automatic alias rules on top of the user's
    /// manual `config.toml` glossary. Manual configuration ALWAYS takes precedence.
    pub fn effective_glossary(&self, manual: &GlossaryConfig) -> GlossaryConfig {
        let mut out = manual.clone();
        for rule in self.rules.values() {
            if rule.state != LearningRuleState::Active || !rule.auto_promotable {
                continue;
            }
            if !manual_allows_active_auto_rule(manual, &rule.from, &rule.to) {
                continue;
            }
            if self.is_ignored(&rule.from, &rule.to) || self.is_source_blocked(&rule.from) {
                continue;
            }
            out.aliases.insert(rule.from.clone(), rule.to.clone());
            if !out.terms.iter().any(|t| t == &rule.to) {
                out.terms.push(rule.to.clone());
            }
        }
        out
    }

    /// Reconcile automatic rules against the user's manual `config.toml` glossary:
    /// - Exact same mapping is superseded by manual config and removed from `rules`.
    /// - Any conflicting automatic rule is frozen to [`LearningRuleState::Conflict`].
    ///
    /// Returns `true` if `self` changed.
    pub fn reconcile_with_manual(&mut self, manual: &GlossaryConfig, unix_ms: Option<u64>) -> bool {
        let mut dirty = false;
        let mut to_remove = Vec::new();
        for (key, rule) in &mut self.rules {
            if rule.state == LearningRuleState::Ignored {
                continue;
            }
            let nf = normalize_learning_key(&rule.from);
            let superseded = manual
                .aliases
                .iter()
                .any(|(mf, mt)| normalize_learning_key(mf) == nf && mt == &rule.to);
            if superseded {
                to_remove.push(key.clone());
                dirty = true;
                continue;
            }
            if !manual_allows_active_auto_rule(manual, &rule.from, &rule.to)
                && rule.state != LearningRuleState::Conflict
            {
                rule.state = LearningRuleState::Conflict;
                rule.reason = Some("与手动词表冲突（手动优先，已冻结）".to_owned());
                rule.scope = Some("已冻结（不生效）".to_owned());
                if let Some(ts) = unix_ms {
                    rule.last_seen_unix_ms = Some(ts);
                }
                dirty = true;
            }
        }
        for key in to_remove {
            if let Some(removed) = self.rules.remove(&key) {
                let nf = normalize_learning_key(&removed.from);
                self.candidates
                    .retain(|_, c| !(normalize_learning_key(&c.from) == nf && c.to == removed.to));
            }
        }
        // Keep legacy `candidates` mirror strictly aligned with `Candidate` rules.
        let prev_cands_len = self.candidates.len();
        self.candidates.retain(|_, c| {
            let nf = normalize_learning_key(&c.from);
            self.rules.values().any(|r| {
                r.state == LearningRuleState::Candidate
                    && normalize_learning_key(&r.from) == nf
                    && r.to == c.to
            })
        });
        if self.candidates.len() != prev_cands_len {
            dirty = true;
        }
        dirty
    }

    /// Remove matching non-ignored automatic rule(s) (`Candidate`, `Active`, or `Conflict`)
    /// without adding to the permanent ignore list and without touching manual `config.toml`.
    /// Permanently ignored rules (`Ignored` / `ignored_pairs`) are preserved so they are never
    /// silently hidden while remaining active in `ignored_pairs`.
    /// Returns `true` if any rule/candidate/block was removed.
    pub fn revoke_rule(&mut self, from: &str, to: Option<&str>) -> bool {
        let nf = normalize_learning_key(from);
        let target_filter = to.map(str::trim).filter(|s| !s.is_empty());
        let matches = |f: &str, t: &str| {
            normalize_learning_key(f) == nf && target_filter.is_none_or(|want| t == want)
        };
        let rule_keys: Vec<String> = self
            .rules
            .iter()
            .filter(|(_, r)| r.state != LearningRuleState::Ignored && matches(&r.from, &r.to))
            .map(|(k, _)| k.clone())
            .collect();
        let mut changed = !rule_keys.is_empty();
        for key in rule_keys {
            self.rules.remove(&key);
        }
        let cand_keys: Vec<String> = self
            .candidates
            .iter()
            .filter(|(_, c)| matches(&c.from, &c.to))
            .map(|(k, _)| k.clone())
            .collect();
        if !cand_keys.is_empty() {
            changed = true;
            for key in cand_keys {
                self.candidates.remove(&key);
            }
        }
        if self.remove_scene_stats_for_pair(from, target_filter) {
            changed = true;
        }
        // Unblock the source only if no remaining conflict rules reference it.
        if !self.rules.values().any(|r| {
            r.state == LearningRuleState::Conflict && normalize_learning_key(&r.from) == nf
        }) {
            let before = self.blocked_sources.len();
            self.blocked_sources
                .retain(|s| normalize_learning_key(s) != nf);
            if self.blocked_sources.len() != before {
                changed = true;
            }
        }
        changed
    }

    /// Permanently ignore `(from -> to)`, freezing its structured record as `Ignored`
    /// so it can never auto-learn or revive. Never touches manual `config.toml`.
    pub fn ignore_rule(&mut self, from: &str, to: &str, unix_ms: Option<u64>) -> bool {
        let from = from.trim();
        let to = to.trim();
        if from.is_empty() || to.is_empty() {
            return false;
        }
        self.ignore_pair(from, to);
        let nf = normalize_learning_key(from);
        let existing_key = self
            .rules
            .iter()
            .find(|(_, r)| normalize_learning_key(&r.from) == nf && r.to == to)
            .map(|(k, _)| k.clone());
        if let Some(key) = existing_key
            && let Some(rule) = self.rules.get_mut(&key)
        {
            rule.state = LearningRuleState::Ignored;
            rule.reason = Some("用户已永久忽略，不会再次自动学习或复活".to_owned());
            rule.scope = Some("永久忽略（不生效）".to_owned());
            if let Some(ts) = unix_ms {
                rule.last_seen_unix_ms = Some(ts);
            }
        } else {
            let key = candidate_key(&nf, to);
            self.rules.insert(
                key,
                AutoAliasRule {
                    from: from.to_owned(),
                    to: to.to_owned(),
                    source: LearningSource::LegacyUnknown,
                    state: LearningRuleState::Ignored,
                    count: 0,
                    last_seen_ms: None,
                    last_seen_unix_ms: unix_ms,
                    reason: Some("用户已永久忽略，不会再次自动学习或复活".to_owned()),
                    scope: Some("永久忽略（不生效）".to_owned()),
                    auto_promotable: false,
                },
            );
            self.prune_oldest_rule_if_needed();
        }
        true
    }

    /// Explicitly unignore a previously ignored `(from -> to)` pair, removing BOTH
    /// the `Ignored` record and its `ignored_pairs` entry so it is never silently hidden.
    /// Does not modify manual `config.toml` or revive any conflicting rules.
    pub fn unignore_rule(&mut self, from: &str, to: &str) -> bool {
        let nf = normalize_learning_key(from);
        let nt = normalize_learning_key(to);
        let before_pairs = self.ignored_pairs.len();
        self.ignored_pairs
            .retain(|(f, t)| !(normalize_learning_key(f) == nf && normalize_learning_key(t) == nt));
        let mut changed = self.ignored_pairs.len() != before_pairs;
        let rule_keys: Vec<String> = self
            .rules
            .iter()
            .filter(|(_, r)| {
                r.state == LearningRuleState::Ignored
                    && normalize_learning_key(&r.from) == nf
                    && normalize_learning_key(&r.to) == nt
            })
            .map(|(k, _)| k.clone())
            .collect();
        if !rule_keys.is_empty() {
            changed = true;
            for k in rule_keys {
                self.rules.remove(&k);
            }
        }
        changed
    }

    /// Execute a locked read-modify-write mutation on `learning.json`, failing closed
    /// on corrupt files so damaged data is never silently overwritten.
    pub fn mutate_with_lock<F>(path: &Path, mutate: F) -> Result<bool, String>
    where
        F: FnOnce(&mut Self) -> bool,
    {
        Self::with_file_lock(path, || {
            let mut store = Self::load_or_error(path)?;
            if !mutate(&mut store) {
                return Ok(false);
            }
            store.save_atomic(path)?;
            Ok(true)
        })
    }

    /// P1.3 `"作为术语"` action: adds canonical target `to` to manual `config.toml`
    /// `glossary.terms` ONLY (hint only, no alias replacement rule) and removes the
    /// matching non-ignored auto rule from `learning.json`.
    /// Verifies inside the cross-process file lock that the exact `(from -> to)` rule
    /// still exists and is actionable, and reports partial success accurately if
    /// `config.toml` was updated before `learning.json` cleanup failed.
    pub fn promote_rule_as_term(
        learning_path: &Path,
        cfg_path: &Path,
        from: &str,
        to: &str,
    ) -> Result<(), String> {
        let from_trim = from.trim();
        let to_trim = to.trim();
        if from_trim.is_empty() || to_trim.is_empty() {
            return Err("触发词或目标术语不能为空".to_owned());
        }
        Self::with_file_lock(learning_path, || {
            let mut store = Self::load_or_error(learning_path)?;
            let nf = normalize_learning_key(from_trim);
            let nt = normalize_learning_key(to_trim);
            let matching = store.rules.values().find(|r| {
                normalize_learning_key(&r.from) == nf && normalize_learning_key(&r.to) == nt
            });
            match matching {
                None => {
                    return Err(
                        "该自动记录已不存在或已被撤销/清空，未写入手动词表；请刷新后重试"
                            .to_owned(),
                    );
                }
                Some(r) if r.state == LearningRuleState::Ignored => {
                    return Err(
                        "该词对已被永久忽略，未写入手动词表；如需启用请先撤销忽略".to_owned()
                    );
                }
                Some(_) => {}
            }
            upsert_glossary_in_toml_file(cfg_path, None, Some(to_trim))
                .map_err(|e| format!("写入手动词表失败：{e}"))?;
            if store.revoke_rule(from_trim, Some(to_trim))
                && let Err(e) = store.save_atomic(learning_path)
            {
                return Err(format!(
                    "手动术语「{to_trim}」已写入 config.toml，但清理自动记录失败：{e}（请刷新后核对）"
                ));
            }
            Ok(())
        })
    }

    /// P1.3 `"总是替换"` action: promotes `(from -> to)` into manual `config.toml`
    /// ONLY when the exact rule still exists (`Candidate`/`Active`) inside the lock,
    /// does not conflict with existing manual rules, and does not revive an ignored
    /// or frozen-conflict rule. Manual rules ALWAYS take precedence.
    pub fn promote_rule_always_replace(
        learning_path: &Path,
        cfg_path: &Path,
        from: &str,
        to: &str,
    ) -> Result<(), String> {
        let from_trim = from.trim();
        let to_trim = to.trim();
        if from_trim.is_empty() || to_trim.is_empty() || from_trim == to_trim {
            return Err("触发词与目标词无效或相同".to_owned());
        }
        Self::with_file_lock(learning_path, || {
            let mut store = Self::load_or_error(learning_path)?;
            let nf = normalize_learning_key(from_trim);
            let nt = normalize_learning_key(to_trim);
            if store.is_ignored(from_trim, to_trim) {
                return Err("该词对已被永久忽略，不会复活；如需启用请先撤销忽略".to_owned());
            }
            let matching = store.rules.values().find(|r| {
                normalize_learning_key(&r.from) == nf && normalize_learning_key(&r.to) == nt
            });
            match matching {
                None => {
                    return Err(
                        "该自动记录已不存在或已被撤销/清空，未写入手动词表；请刷新后重试"
                            .to_owned(),
                    );
                }
                Some(r) if r.state == LearningRuleState::Ignored => {
                    return Err("该词对已被永久忽略，不会复活；如需启用请先撤销忽略".to_owned());
                }
                Some(r) if r.state == LearningRuleState::Conflict => {
                    return Err(
                        "该词条存在冲突已冻结，不会自动覆盖；请先撤销冲突或手动在词表中添加"
                            .to_owned(),
                    );
                }
                Some(r) if !r.auto_promotable => {
                    return Err(
                        "该词对属于歧义候选，不允许自动或一键转为全局替换；可选择“作为术语”或在个人词表中手动确认"
                            .to_owned(),
                    );
                }
                Some(_) => {}
            }
            if store.is_source_blocked(from_trim)
                || store.rules.values().any(|r| {
                    r.state == LearningRuleState::Conflict && normalize_learning_key(&r.from) == nf
                })
            {
                return Err(
                    "该词条存在冲突已冻结，不会自动覆盖；请先撤销冲突或手动在词表中添加".to_owned(),
                );
            }
            // Check manual config conflicts INSIDE the lock to avoid TOCTOU races.
            if cfg_path.exists() {
                let raw = std::fs::read_to_string(cfg_path)
                    .map_err(|e| format!("读取手动配置失败：{e}"))?;
                let cfg =
                    Config::from_toml_str(&raw).map_err(|e| format!("解析手动配置失败：{e}"))?;
                for (mf, mt) in &cfg.glossary.aliases {
                    let emf = normalize_learning_key(mf);
                    let emt = normalize_learning_key(mt);
                    if emf == nf && mt != to_trim {
                        return Err(format!(
                            "手动词表已存在「{mf} → {mt}」，手动规则优先，未覆盖"
                        ));
                    }
                    if emf == nt && emt == nf && nf != nt {
                        return Err(format!("手动词表已存在反向规则「{mf} → {mt}」，未自动覆盖"));
                    }
                }
            }
            upsert_glossary_in_toml_file(cfg_path, Some((from_trim, to_trim)), Some(to_trim))
                .map_err(|e| format!("写入手动词表失败：{e}"))?;
            if store.revoke_rule(from_trim, Some(to_trim))
                && let Err(e) = store.save_atomic(learning_path)
            {
                return Err(format!(
                    "手动规则「{from_trim} → {to_trim}」已写入 config.toml，但清理自动记录失败：{e}（请刷新后核对）"
                ));
            }
            Ok(())
        })
    }

    /// Clear all automatic learning records while preserving `paused` and manual `config.toml`.
    pub fn clear_auto_data(&mut self) {
        self.rules.clear();
        self.candidates.clear();
        self.filler_removals.clear();
        self.layout_preferences.clear();
        self.observed_events.clear();
        self.term_usage.clear();
        self.ignored_pairs.clear();
        self.blocked_sources.clear();
        self.scene_disambig_stats.clear();
    }

    /// Record an opaque observation ID so duplicate triggers for the same event
    /// never double-count corrections, fillers, or layout stats.
    /// Returns `true` if newly recorded, `false` if already seen.
    pub fn mark_observation_seen(&mut self, event_key: &str) -> bool {
        let key = event_key.trim();
        if key.is_empty() {
            return true;
        }
        if self.observed_events.iter().any(|k| k == key) {
            return false;
        }
        if self.observed_events.len() >= MAX_OBSERVED_EVENTS {
            self.observed_events.remove(0);
        }
        self.observed_events.push(key.to_owned());
        true
    }

    /// Surface an ambiguous (non-auto-promotable) candidate in the Learning Center
    /// for manual user confirmation (`仅本次` / `作为术语` / `总是替换` / `忽略`).
    /// Guaranteed NEVER to auto-promote, NEVER to enter `candidates` or `effective_glossary`,
    /// and skipped if ignored, blocked, sensitive, paused, or already mapped.
    pub fn record_ambiguous_candidate(
        &mut self,
        manual_glossary: &GlossaryConfig,
        from: &str,
        to: &str,
        source: LearningSource,
        now_ms: u64,
        unix_ms: u64,
    ) -> bool {
        if self.paused {
            return false;
        }
        let from = from.trim();
        let to = to.trim();
        if from.is_empty()
            || to.is_empty()
            || from == to
            || is_sensitive_text(from)
            || is_sensitive_text(to)
            || self.is_ignored(from, to)
            || self.is_source_blocked(from)
        {
            return false;
        }
        let nf = normalize_learning_key(from);
        if manual_glossary
            .aliases
            .iter()
            .any(|(mf, mt)| normalize_learning_key(mf) == nf && mt == to)
        {
            return false;
        }
        let key = candidate_key(&nf, to);
        if let Some(existing) = self.rules.get_mut(&key) {
            if existing.state != LearningRuleState::Candidate || existing.auto_promotable {
                return false;
            }
            existing.count = existing.count.saturating_add(1);
            existing.source = source;
            existing.last_seen_ms = Some(now_ms);
            existing.last_seen_unix_ms = Some(unix_ms);
            return true;
        }
        self.rules.insert(
            key,
            AutoAliasRule {
                from: from.to_owned(),
                to: to.to_owned(),
                source,
                state: LearningRuleState::Candidate,
                count: 1,
                last_seen_ms: Some(now_ms),
                last_seen_unix_ms: Some(unix_ms),
                reason: Some("歧义候选（不会自动晋升，请手动选择处理方式）".to_owned()),
                scope: Some("仅人工确认（绝不自动生效）".to_owned()),
                auto_promotable: false,
            },
        );
        self.prune_oldest_rule_if_needed();
        true
    }

    /// Collect **ALL** eligible personal ambiguous confusion pairs without premature
    /// truncation so per-occurrence contextual ranking can elevate even low-frequency
    /// targets before trimming the displayed list to 3.
    pub fn personal_disambiguation_all_entries(
        &self,
        manual_glossary: &GlossaryConfig,
    ) -> Vec<(String, Vec<(String, u32)>)> {
        let mut grouped: BTreeMap<String, (String, Vec<(String, u32)>)> = BTreeMap::new();
        for rule in self.rules.values() {
            if rule.state != LearningRuleState::Candidate
                || rule.auto_promotable
                || rule.count < DEFAULT_AUTO_PROMOTE_THRESHOLD
            {
                continue;
            }
            let from = rule.from.trim();
            let to = rule.to.trim();
            if from.is_empty()
                || to.is_empty()
                || from == to
                || is_sensitive_text(from)
                || is_sensitive_text(to)
                || self.is_ignored(from, to)
                || self.is_source_blocked(from)
            {
                continue;
            }
            let nf = normalize_learning_key(from);
            if manual_glossary
                .aliases
                .iter()
                .any(|(mf, mt)| normalize_learning_key(mf) == nf && mt == to)
            {
                continue;
            }
            let entry = grouped
                .entry(nf)
                .or_insert_with(|| (from.to_owned(), Vec::new()));
            if let Some(existing) = entry.1.iter_mut().find(|(t, _)| t == to) {
                existing.1 = existing.1.max(rule.count);
            } else {
                entry.1.push((to.to_owned(), rule.count));
            }
        }
        let mut out: Vec<(String, Vec<(String, u32)>)> = grouped
            .into_values()
            .map(|(from, mut targets)| {
                targets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                (from, targets)
            })
            .filter(|(_, cands)| !cands.is_empty())
            .collect();
        out.sort_by(|a, b| {
            let max_a = a.1.first().map(|t| t.1).unwrap_or(0);
            let max_b = b.1.first().map(|t| t.1).unwrap_or(0);
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| b.0.len().cmp(&a.0.len()))
                .then_with(|| max_b.cmp(&max_a))
                .then_with(|| a.0.cmp(&b.0))
        });
        out
    }

    /// Collect personal ambiguous confusion pairs eligible for **local per-occurrence**
    /// disambiguation suggestions (`state == Candidate && !auto_promotable && count >= 2`).
    ///
    /// Multiple distinct targets sharing the same normalized `from` are grouped together
    /// (highest count first, then lexicographic, capped at 3) so the user chooses per
    /// occurrence without guessing. Reverse pairs (`A -> B` and `B -> A`) remain independent.
    /// Respects ignored pairs, blocked sources, sensitivity guards, and manual aliases.
    pub fn personal_disambiguation_entries(
        &self,
        manual_glossary: &GlossaryConfig,
    ) -> Vec<(String, Vec<String>, u32)> {
        self.personal_disambiguation_all_entries(manual_glossary)
            .into_iter()
            .map(|(from, mut targets)| {
                let top_count = targets.first().map(|t| t.1).unwrap_or(0);
                targets.truncate(3);
                let cands: Vec<String> = targets.into_iter().map(|(t, _)| t).collect();
                (from, cands, top_count)
            })
            .collect()
    }

    /// Observe an explicit layout adjustment for statistics only (never modifies `config.toml`).
    pub fn observe_layout_preference(&mut self, pref: &str) -> bool {
        let trimmed = pref.trim();
        if trimmed.is_empty() {
            return false;
        }
        let entry = self
            .layout_preferences
            .entry(trimmed.to_owned())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        true
    }

    /// Explicitly adopt a graded filler cleanup preference (stored in `learning.json`,
    /// never mutates manual `config.toml`). Rejects any word outside [`ADOPTABLE_FILLERS`]
    /// so negations, numbers, or technical terms can never be adopted.
    pub fn adopt_filler_adaptation(&mut self, word: &str, level: FillerAdaptLevel) -> bool {
        let w = word.trim();
        if w.is_empty() || !is_adoptable_filler(w) {
            return false;
        }
        if self.adapted_fillers.get(w) == Some(&level) {
            return false;
        }
        self.adapted_fillers.insert(w.to_owned(), level);
        true
    }

    /// UI-facing adoption guard: requires BOTH allowlist membership AND that the word is
    /// still present in observations or already adopted (rejecting stale/cleared suggestions).
    pub fn adopt_observed_filler(&mut self, word: &str, level: FillerAdaptLevel) -> bool {
        let w = word.trim();
        if !self.filler_removals.contains_key(w) && !self.adapted_fillers.contains_key(w) {
            return false;
        }
        self.adopt_filler_adaptation(w, level)
    }

    /// Revoke a previously adopted filler cleanup preference without deleting observation stats.
    pub fn revoke_filler_adaptation(&mut self, word: &str) -> bool {
        self.adapted_fillers.remove(word.trim()).is_some()
    }

    /// Explicitly adopt a layout preference (handles mutually exclusive pairs cleanly).
    pub fn adopt_layout_adaptation(&mut self, key: &str) -> bool {
        let k = key.trim();
        if !matches!(
            k,
            "split_paragraph" | "merge_paragraph" | "format_list" | "add_quotes" | "remove_quotes"
        ) {
            return false;
        }
        let mut changed = false;
        let opposite = match k {
            "split_paragraph" => Some("merge_paragraph"),
            "merge_paragraph" => Some("split_paragraph"),
            "add_quotes" => Some("remove_quotes"),
            "remove_quotes" => Some("add_quotes"),
            _ => None,
        };
        if let Some(opp) = opposite {
            let before = self.adapted_layouts.len();
            self.adapted_layouts.retain(|x| x != opp);
            if self.adapted_layouts.len() != before {
                changed = true;
            }
        }
        if !self.adapted_layouts.iter().any(|x| x == k) {
            self.adapted_layouts.push(k.to_owned());
            changed = true;
        }
        changed
    }

    /// UI-facing layout adoption guard: requires BOTH a valid layout key AND that it is
    /// still present in observations or already adopted (rejecting stale/cleared suggestions).
    pub fn adopt_observed_layout(&mut self, key: &str) -> bool {
        let k = key.trim();
        if !self.layout_preferences.contains_key(k) && !self.adapted_layouts.iter().any(|x| x == k)
        {
            return false;
        }
        self.adopt_layout_adaptation(k)
    }

    /// Revoke a previously adopted layout preference without deleting observation stats.
    pub fn revoke_layout_adaptation(&mut self, key: &str) -> bool {
        let k = key.trim();
        let before = self.adapted_layouts.len();
        self.adapted_layouts.retain(|x| x != k);
        self.adapted_layouts.len() != before
    }

    /// One-click reset to unadapted state: clears ONLY adopted filler/layout adaptations,
    /// strictly preserving manual `config.toml`, glossary terms/aliases, curated examples,
    /// observation counts, learning rules, ignored list, and `paused`.
    pub fn reset_style_adaptations(&mut self) -> bool {
        let changed = !self.adapted_fillers.is_empty() || !self.adapted_layouts.is_empty();
        self.adapted_fillers.clear();
        self.adapted_layouts.clear();
        changed
    }

    /// Layer explicitly adopted local style adaptations on top of `base` WITHOUT mutating
    /// manual fields. Explicit switches, `Verbatim`, and `FixOnly` always take precedence.
    pub fn apply_style_adaptation(&self, base: &StyleConfig) -> StyleConfig {
        let mut out = base.clone();
        out.adapted_fillers.clear();
        out.adapted_layouts.clear();

        // Explicit `FixOnly` or `Verbatim` or `!clean_fillers` overrides adopted fillers.
        if !base.fix_only_mode && base.clean_fillers && base.conciseness != Conciseness::Verbatim {
            for (word, level) in &self.adapted_fillers {
                if base.keep_words.iter().any(|k| k.trim() == word) {
                    continue;
                }
                if base.remove_fillers.iter().any(|m| m.trim() == word) {
                    continue;
                }
                out.adapted_fillers.push((word.clone(), level.as_code()));
            }
        }

        // Explicit `FixOnly`, `List`, `Verbatim`, or disabled formatting switches override adopted layouts.
        if !base.fix_only_mode
            && !base.list_mode
            && base.semantic_formatting
            && base.conciseness != Conciseness::Verbatim
        {
            for key in &self.adapted_layouts {
                let allowed = match key.as_str() {
                    "split_paragraph" | "merge_paragraph" => base.auto_paragraphs,
                    "format_list" => base.auto_lists,
                    "add_quotes" | "remove_quotes" => true,
                    _ => false,
                };
                if allowed {
                    out.adapted_layouts.push(key.clone());
                }
            }
        }
        out
    }

    /// Build structured optional style suggestions for GTK4 and Tauri Learning Center UIs.
    pub fn build_style_suggestions(&self, manual_style: &StyleConfig) -> Vec<StyleSuggestion> {
        let mut out = Vec::new();

        // 1. Filler suggestions: include every observed filler AND any already-adopted filler.
        let mut filler_keys: BTreeSet<String> = self
            .filler_removals
            .keys()
            .chain(self.adapted_fillers.keys())
            .cloned()
            .collect();
        // Exclude non-adopted entries already explicitly managed in manual `style.remove_fillers`,
        // while keeping ALREADY-ADOPTED records visible & revocable with an override note.
        filler_keys.retain(|w| {
            self.adapted_fillers.contains_key(w)
                || !manual_style.remove_fillers.iter().any(|m| m.trim() == w)
        });
        for word in filler_keys {
            let count = self.filler_removals.get(&word).copied().unwrap_or(0);
            let level = self.adapted_fillers.get(&word).copied();
            let adopted = level.is_some();
            let mut reasons: Vec<&str> = Vec::new();
            if manual_style.remove_fillers.iter().any(|m| m.trim() == word) {
                reasons.push("手动 remove_fillers 已包含该词（手动配置优先，可撤销此采纳记录）");
            }
            if manual_style.keep_words.iter().any(|k| k.trim() == word) {
                reasons.push("已在手动保留词列表中（不会清理）");
            }
            if !manual_style.clean_fillers {
                reasons.push("当前已关闭「清理纯口癖」");
            }
            if manual_style.conciseness == Conciseness::Verbatim {
                reasons.push("当前为「原声保留」档");
            }
            let (overridden, override_note) = if reasons.is_empty() {
                (false, None)
            } else {
                (true, Some(reasons.join("；")))
            };
            out.push(StyleSuggestion {
                kind: "filler",
                label: word.clone(),
                count,
                reason: if count > 0 {
                    format!("已观察到你手动删除该词 {count} 次；仅在无实义填充/停顿处清理，保留强调与引语")
                } else {
                    "已手动采纳的口癖偏好；仅在无实义填充/停顿处清理，保留强调与引语".to_owned()
                },
                scope: "仅本机整理（远端请求绝不发送）".to_owned(),
                adopted,
                level,
                overridden_by_setting: overridden,
                override_note,
                key: word,
            });
        }

        // 2. Layout suggestions: include every observed layout pref AND any already-adopted pref.
        let layout_keys: BTreeSet<String> = self
            .layout_preferences
            .keys()
            .chain(self.adapted_layouts.iter())
            .cloned()
            .collect();
        for key in layout_keys {
            let count = self.layout_preferences.get(&key).copied().unwrap_or(0);
            let adopted = self.adapted_layouts.iter().any(|k| k == &key);
            let mut reasons: Vec<&str> = Vec::new();
            if manual_style.conciseness == Conciseness::Verbatim {
                reasons.push("当前为「原声保留」档");
            }
            if !manual_style.semantic_formatting {
                reasons.push("当前已关闭「语义排版」");
            }
            if matches!(key.as_str(), "split_paragraph" | "merge_paragraph")
                && !manual_style.auto_paragraphs
            {
                reasons.push("当前已关闭「自动分段」");
            }
            if key == "format_list" && !manual_style.auto_lists {
                reasons.push("当前已关闭「自动列表」");
            }
            let (overridden, override_note) = if reasons.is_empty() {
                (false, None)
            } else {
                (true, Some(reasons.join("；")))
            };
            out.push(StyleSuggestion {
                kind: "layout",
                label: layout_preference_label(&key).to_owned(),
                count,
                reason: format!("已观察到该排版调整 {count} 次；显式采纳后仅在本机作为软偏好"),
                scope: "仅本机整理（远端请求绝不发送）".to_owned(),
                adopted,
                level: None,
                overridden_by_setting: overridden,
                override_note,
                key,
            });
        }

        out.sort_by(|a, b| {
            a.kind
                .cmp(b.kind)
                .then_with(|| b.adopted.cmp(&a.adopted))
                .then_with(|| b.count.cmp(&a.count))
                .then_with(|| a.key.cmp(&b.key))
        });
        out
    }

    /// Observe a predefined filler word deletion for statistics only (never modifies `config.toml`).
    pub fn observe_removed_filler(&mut self, filler: &str) -> bool {
        let trimmed = filler.trim();
        if trimmed.is_empty() {
            return false;
        }
        let entry = self.filler_removals.entry(trimmed.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
        true
    }

    /// Record an automatic correction with explicit origin source and real Unix timestamp.
    /// Promoted rules become [`LearningRuleState::Active`] inside `learning.json` and
    /// are NEVER written into manual `config.toml`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_auto_correction_with_meta(
        &mut self,
        manual_glossary: &GlossaryConfig,
        from: &str,
        to: &str,
        source: LearningSource,
        now_ms: u64,
        unix_ms: u64,
        promote_threshold: u32,
    ) -> RecordAutoOutcome {
        if self.paused {
            return RecordAutoOutcome::Rejected;
        }
        let from = from.trim();
        let to = to.trim();
        if is_sensitive_text(from) || is_sensitive_text(to) {
            return RecordAutoOutcome::Rejected;
        }
        match self.check_auto_alias(manual_glossary, from, to) {
            AutoAliasDecision::AlreadyMapped => return RecordAutoOutcome::AlreadyMapped,
            AutoAliasDecision::Reject => return RecordAutoOutcome::Rejected,
            AutoAliasDecision::Conflict => {
                let nf = normalize_learning_key(from);
                let nt = normalize_learning_key(to);
                let has_reverse = self.candidates.values().any(|entry| {
                    normalize_learning_key(&entry.from) == nt
                        && normalize_learning_key(&entry.to) == nf
                }) || self.rules.values().any(|rule| {
                    matches!(
                        rule.state,
                        LearningRuleState::Candidate | LearningRuleState::Active
                    ) && normalize_learning_key(&rule.from) == nt
                        && normalize_learning_key(&rule.to) == nf
                });
                self.freeze_source_conflict(&nf, unix_ms);
                if has_reverse {
                    self.freeze_source_conflict(&nt, unix_ms);
                }
                // Record the conflicting observation itself so the user can inspect it.
                let key = candidate_key(&nf, to);
                self.rules
                    .entry(key)
                    .and_modify(|r| {
                        r.state = LearningRuleState::Conflict;
                        r.source = source;
                        r.count = r.count.saturating_add(1);
                        r.last_seen_unix_ms = Some(unix_ms);
                        r.reason = Some("存在同源多目标或反向冲突，已冻结".to_owned());
                        r.scope = Some("已冻结（不生效）".to_owned());
                    })
                    .or_insert_with(|| AutoAliasRule {
                        from: from.to_owned(),
                        to: to.to_owned(),
                        source,
                        state: LearningRuleState::Conflict,
                        count: 1,
                        last_seen_ms: Some(now_ms),
                        last_seen_unix_ms: Some(unix_ms),
                        reason: Some("存在同源多目标或反向冲突，已冻结".to_owned()),
                        scope: Some("已冻结（不生效）".to_owned()),
                        auto_promotable: false,
                    });
                self.prune_oldest_rule_if_needed();
                return RecordAutoOutcome::Conflicted;
            }
            AutoAliasDecision::Allow => {}
        }

        let nf = normalize_learning_key(from);
        let threshold = promote_threshold.max(1);
        let existing_rule_key = self
            .rules
            .iter()
            .find(|(_, r)| normalize_learning_key(&r.from) == nf && r.to == to)
            .map(|(k, _)| k.clone());
        let key = existing_rule_key.unwrap_or_else(|| candidate_key(&nf, to));
        let rule = self
            .rules
            .entry(key.clone())
            .or_insert_with(|| AutoAliasRule {
                from: from.to_owned(),
                to: to.to_owned(),
                source,
                state: LearningRuleState::Candidate,
                count: 0,
                last_seen_ms: Some(now_ms),
                last_seen_unix_ms: Some(unix_ms),
                reason: Some("无冲突拼写或音译修正（未达阈值）".to_owned()),
                scope: Some("仅候选观察（未生效）".to_owned()),
                auto_promotable: true,
            });
        rule.count = rule.count.saturating_add(1);
        rule.source = source;
        rule.last_seen_ms = Some(now_ms);
        rule.last_seen_unix_ms = Some(unix_ms);

        let cand_existing_key = self
            .candidates
            .iter()
            .find(|(_, entry)| normalize_learning_key(&entry.from) == nf && entry.to == to)
            .map(|(k, _)| k.clone());
        if rule.count >= threshold {
            rule.state = LearningRuleState::Active;
            rule.reason = Some("跨次无冲突修正，已作为自动叠加规则启用".to_owned());
            rule.scope = Some("全局词表叠加（手动优先）".to_owned());
            if let Some(ck) = cand_existing_key {
                self.candidates.remove(&ck);
            }
            self.record_term_hit(to, unix_ms);
            self.prune_oldest_rule_if_needed();
            RecordAutoOutcome::Promoted
        } else {
            rule.state = LearningRuleState::Candidate;
            let ck = cand_existing_key.unwrap_or_else(|| key.clone());
            let entry = self.candidates.entry(ck).or_insert_with(|| CandidateEntry {
                from: from.to_owned(),
                to: to.to_owned(),
                count: 0,
                last_seen_ms: now_ms,
            });
            entry.count = rule.count;
            entry.last_seen_ms = now_ms;
            if self.candidates.len() > MAX_CANDIDATES {
                self.prune_oldest_candidate();
            }
            self.prune_oldest_rule_if_needed();
            RecordAutoOutcome::Recorded
        }
    }

    fn freeze_source_conflict(&mut self, norm_source: &str, unix_ms: u64) {
        for rule in self.rules.values_mut() {
            if rule.state != LearningRuleState::Ignored
                && normalize_learning_key(&rule.from) == norm_source
            {
                rule.state = LearningRuleState::Conflict;
                rule.reason = Some("存在同源多目标或反向冲突，已冻结".to_owned());
                rule.scope = Some("已冻结（不生效）".to_owned());
                rule.last_seen_unix_ms = Some(unix_ms);
            }
        }
        self.block_source(norm_source);
    }

    fn prune_oldest_rule_if_needed(&mut self) {
        while self.rules.len() > MAX_RULES {
            // Prefer pruning oldest non-active, non-ignored rules first.
            let drop_key = self
                .rules
                .iter()
                .filter(|(_, r)| r.state == LearningRuleState::Candidate)
                .min_by_key(|(_, r)| (r.count, r.last_seen_unix_ms.unwrap_or(0)))
                .or_else(|| {
                    self.rules
                        .iter()
                        .filter(|(_, r)| r.state == LearningRuleState::Conflict)
                        .min_by_key(|(_, r)| r.last_seen_unix_ms.unwrap_or(0))
                })
                .or_else(|| {
                    self.rules
                        .iter()
                        .min_by_key(|(_, r)| (r.count, r.last_seen_unix_ms.unwrap_or(0)))
                })
                .map(|(k, _)| k.clone());
            match drop_key {
                Some(k) => {
                    self.rules.remove(&k);
                }
                None => break,
            }
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
        self.save_atomic_bytes(path).map(|_| ())
    }

    /// Atomically write `self` to `path` and return the exact serialized bytes written.
    pub fn save_atomic_bytes(&self, path: &Path) -> Result<Vec<u8>, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("create learning dir failed: {e}"))?;
        }
        let body = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("serialize learning store failed: {e}"))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = path.with_file_name(format!(".learning.json.tmp.{}.{nanos}", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
            }
            f.write_all(&body)?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("write learning store failed: {e}"));
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("replace learning store failed: {e}"));
        }
        Ok(body)
    }

    pub fn is_ignored(&self, from: &str, to: &str) -> bool {
        let nf = normalize_learning_key(from);
        let nt = normalize_learning_key(to);
        self.ignored_pairs
            .iter()
            .any(|(f, t)| normalize_learning_key(f) == nf && normalize_learning_key(t) == nt)
    }

    pub fn is_source_blocked(&self, from: &str) -> bool {
        let nf = normalize_learning_key(from);
        self.blocked_sources
            .iter()
            .any(|s| normalize_learning_key(s) == nf)
    }

    /// Block a source term from future automatic learning and drop its pending candidates.
    /// Returns `true` if `LearningStore` state changed.
    pub fn block_source(&mut self, from: impl Into<String>) -> bool {
        let nf = normalize_learning_key(&from.into());
        if nf.is_empty() {
            return false;
        }
        let mut dirty = self.clear_candidates_for_source(&nf);
        if self.scene_disambig_stats.remove(&nf).is_some() {
            dirty = true;
        }
        if !self
            .blocked_sources
            .iter()
            .any(|s| normalize_learning_key(s) == nf)
        {
            if self.blocked_sources.len() >= MAX_BLOCKED_SOURCES {
                self.blocked_sources.remove(0);
            }
            self.blocked_sources.push(nf);
            dirty = true;
        }
        dirty
    }

    /// Remove any pending candidates whose normalized source matches `from`.
    /// Returns `true` if any candidate was removed.
    pub fn clear_candidates_for_source(&mut self, from: &str) -> bool {
        let nf = normalize_learning_key(from);
        let keys_to_remove: Vec<String> = self
            .candidates
            .iter()
            .filter(|(_, entry)| normalize_learning_key(&entry.from) == nf)
            .map(|(k, _)| k.clone())
            .collect();
        let removed = !keys_to_remove.is_empty();
        for key in keys_to_remove {
            self.candidates.remove(&key);
        }
        removed
    }

    pub fn ignore_pair(&mut self, from: impl Into<String>, to: impl Into<String>) {
        let from = from.into();
        let to = to.into();
        let nf = normalize_learning_key(&from);
        let nt = normalize_learning_key(&to);
        let keys_to_remove: Vec<String> = self
            .candidates
            .iter()
            .filter(|(_, entry)| {
                normalize_learning_key(&entry.from) == nf && normalize_learning_key(&entry.to) == nt
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys_to_remove {
            self.candidates.remove(&key);
        }
        if !self.is_ignored(&from, &to) {
            if self.ignored_pairs.len() >= MAX_IGNORED_PAIRS {
                self.ignored_pairs.remove(0);
            }
            self.ignored_pairs.push((from.clone(), to.clone()));
        }
        self.remove_scene_stats_for_pair(&from, Some(&to));
    }

    /// Record one confirmed choice for `(from, to)` inside a coarse built-in scene.
    /// Bounded, privacy-safe (only built-in scene slug + counter), skipped when paused,
    /// sensitive, ignored, or source-blocked.
    pub fn record_scene_disambig_confirm(
        &mut self,
        manual_glossary: &GlossaryConfig,
        from: &str,
        to: &str,
        scene: crate::scene::DictationScene,
    ) -> bool {
        if self.paused {
            return false;
        }
        let from_t = from.trim();
        let to_t = to.trim();
        if from_t.is_empty()
            || to_t.is_empty()
            || from_t == to_t
            || is_sensitive_text(from_t)
            || is_sensitive_text(to_t)
            || self.is_ignored(from_t, to_t)
            || self.is_source_blocked(from_t)
        {
            return false;
        }
        let nf = normalize_learning_key(from_t);
        // Defense-in-depth: ONLY allow existing eligible ambiguous candidate rules
        // so arbitrary free text can NEVER enter `scene_disambig_stats`.
        let is_existing_candidate = self.rules.values().any(|r| {
            r.state == LearningRuleState::Candidate
                && !r.auto_promotable
                && normalize_learning_key(&r.from) == nf
                && r.to.trim() == to_t
        });
        if !is_existing_candidate {
            return false;
        }
        if manual_glossary
            .aliases
            .iter()
            .any(|(mf, mt)| normalize_learning_key(mf) == nf && mt == to_t)
        {
            return false;
        }
        if !self.scene_disambig_stats.contains_key(&nf)
            && self.scene_disambig_stats.len() >= MAX_SCENE_STATS_SOURCES
            && let Some(evict) = self
                .scene_disambig_stats
                .iter()
                .min_by_key(|(_, targets)| {
                    targets
                        .values()
                        .flat_map(|s| s.values())
                        .copied()
                        .sum::<u32>()
                })
                .map(|(k, _)| k.clone())
        {
            self.scene_disambig_stats.remove(&evict);
        }
        let targets = self.scene_disambig_stats.entry(nf).or_default();
        if !targets.contains_key(to_t)
            && targets.len() >= MAX_SCENE_STATS_TARGETS
            && let Some(evict) = targets
                .iter()
                .min_by_key(|(_, s)| s.values().copied().sum::<u32>())
                .map(|(k, _)| k.clone())
        {
            targets.remove(&evict);
        }
        let scenes = targets.entry(to_t.to_owned()).or_default();
        let slot = scenes.entry(scene.as_str().to_owned()).or_insert(0);
        if *slot >= MAX_SCENE_CONFIRM_COUNT {
            return false;
        }
        *slot += 1;
        true
    }

    /// Weaken a previously confirmed `(from, to)` preference strictly inside `scene`
    /// (called when a user explicitly overrides a clicked suggestion back to the original
    /// word or another target before confirming). Never touches other scenes or manual config.
    pub fn weaken_scene_disambig_confirm(
        &mut self,
        from: &str,
        to: &str,
        scene: crate::scene::DictationScene,
    ) -> bool {
        if self.paused {
            return false;
        }
        let nf = normalize_learning_key(from);
        let nt = to.trim();
        let mut changed = false;
        let mut drop_target = false;
        let mut drop_source = false;
        if let Some(targets) = self.scene_disambig_stats.get_mut(&nf) {
            if let Some(scenes) = targets.get_mut(nt) {
                if let Some(slot) = scenes.get_mut(scene.as_str()) {
                    if *slot > 1 {
                        *slot -= 1;
                    } else {
                        scenes.remove(scene.as_str());
                    }
                    changed = true;
                }
                drop_target = scenes.is_empty();
            }
            if drop_target {
                targets.remove(nt);
            }
            drop_source = targets.is_empty();
        }
        if drop_source {
            self.scene_disambig_stats.remove(&nf);
        }
        changed
    }

    /// Return the persisted confirmation count for `(from, to)` strictly in `scene`.
    pub fn scene_disambig_confirm_count(
        &self,
        from: &str,
        to: &str,
        scene: crate::scene::DictationScene,
    ) -> u32 {
        let nf = normalize_learning_key(from);
        self.scene_disambig_stats
            .get(&nf)
            .and_then(|targets| targets.get(to.trim()))
            .and_then(|scenes| scenes.get(scene.as_str()))
            .copied()
            .unwrap_or(0)
    }

    fn remove_scene_stats_for_pair(&mut self, from: &str, to: Option<&str>) -> bool {
        let nf = normalize_learning_key(from);
        if let Some(target) = to.map(str::trim).filter(|s| !s.is_empty()) {
            let mut drop_source = false;
            let mut removed = false;
            if let Some(targets) = self.scene_disambig_stats.get_mut(&nf) {
                removed = targets.remove(target).is_some();
                drop_source = targets.is_empty();
            }
            if drop_source {
                self.scene_disambig_stats.remove(&nf);
            }
            removed
        } else {
            self.scene_disambig_stats.remove(&nf).is_some()
        }
    }

    /// Shared glossary/ignore/blocked/candidate conflict checks (case-insensitive).
    fn check_alias_guards(
        &self,
        glossary: &GlossaryConfig,
        from: &str,
        to: &str,
    ) -> AutoAliasDecision {
        let from = from.trim();
        let to = to.trim();
        if from.is_empty() || to.is_empty() || from == to {
            return AutoAliasDecision::Reject;
        }
        let nf = normalize_learning_key(from);
        let nt = normalize_learning_key(to);

        // 1. Protect existing alias mappings (case-insensitive).
        for (existing_from, existing_to) in &glossary.aliases {
            let ef = normalize_learning_key(existing_from);
            let et = normalize_learning_key(existing_to);
            if ef == nf {
                return if existing_to == to {
                    AutoAliasDecision::AlreadyMapped
                } else {
                    AutoAliasDecision::Reject
                };
            }
            // Reverse conflict (`A -> B` exists, reject `B -> A`).
            if ef == nt && et == nf {
                return AutoAliasDecision::Reject;
            }
            // Existing canonical target protected from being rewritten as an alias source,
            // except exact casing alignment targeting that canonical spelling itself (`hyprland` -> `Hyprland`).
            if et == nf && !(from.eq_ignore_ascii_case(to) && existing_to == to) {
                return AutoAliasDecision::Reject;
            }
            // Reject chaining into an existing non-casing alias source (`baz -> foo` when `foo -> bar`).
            // Casing-only aliases (`xdc -> XDC`) still allow multi-variant mishearings targeting `XDC`.
            if ef == nt && ef != et {
                return AutoAliasDecision::Reject;
            }
        }

        // 2. Protect existing canonical glossary terms (case-insensitive), allowing only
        //    exact casing alignment to that declared canonical term (`xdc` -> `XDC`).
        if glossary
            .terms
            .iter()
            .any(|t| normalize_learning_key(t) == nf)
        {
            let exact_term_casing = from.eq_ignore_ascii_case(to)
                && glossary.terms.iter().any(|t| t == to)
                && !glossary.terms.iter().any(|t| t == from);
            if !exact_term_casing {
                return AutoAliasDecision::Reject;
            }
        }

        // 3. Respect ignored pairs and previously conflicted/blocked sources (case-insensitive).
        if self.is_ignored(from, to) || self.is_source_blocked(from) {
            return AutoAliasDecision::Reject;
        }

        // 4. Detect conflicts against pending candidates AND active/conflicted rules.
        for entry in self.candidates.values() {
            let cf = normalize_learning_key(&entry.from);
            let ct = normalize_learning_key(&entry.to);
            if cf == nf && entry.to != to {
                return AutoAliasDecision::Conflict;
            }
            if nf != nt && cf == nt && ct == nf {
                return AutoAliasDecision::Conflict;
            }
        }
        for rule in self.rules.values() {
            if rule.state == LearningRuleState::Ignored {
                continue;
            }
            if !rule.auto_promotable && rule.state != LearningRuleState::Conflict {
                continue;
            }
            let cf = normalize_learning_key(&rule.from);
            let ct = normalize_learning_key(&rule.to);
            if rule.state == LearningRuleState::Conflict && cf == nf {
                return AutoAliasDecision::Reject;
            }
            if cf == nf {
                return if rule.to == to {
                    if rule.state == LearningRuleState::Active {
                        AutoAliasDecision::AlreadyMapped
                    } else {
                        AutoAliasDecision::Allow
                    }
                } else {
                    AutoAliasDecision::Conflict
                };
            }
            if nf != nt && cf == nt && ct == nf {
                return AutoAliasDecision::Conflict;
            }
            if rule.state == LearningRuleState::Active
                && ct == nf
                && !(from.eq_ignore_ascii_case(to) && rule.to == to)
            {
                return AutoAliasDecision::Reject;
            }
        }

        AutoAliasDecision::Allow
    }

    /// Return `true` when showing a **manual** `+ 记词` chip in the draft bar
    /// does not conflict with existing terms, aliases, ignore lists, or candidates.
    pub fn check_manual_alias_suggestion(
        &self,
        glossary: &GlossaryConfig,
        from: &str,
        to: &str,
    ) -> bool {
        self.check_alias_guards(glossary, from, to) == AutoAliasDecision::Allow
    }

    /// Check whether `(from -> to)` is safe to auto-learn against the current
    /// glossary and pending learning state without mutating `self`.
    pub fn check_auto_alias(
        &self,
        glossary: &GlossaryConfig,
        from: &str,
        to: &str,
    ) -> AutoAliasDecision {
        let from = from.trim();
        let to = to.trim();
        match self.check_alias_guards(glossary, from, to) {
            AutoAliasDecision::Allow => {
                if is_safe_auto_alias(from, to, &glossary.terms) {
                    AutoAliasDecision::Allow
                } else {
                    AutoAliasDecision::Reject
                }
            }
            other => other,
        }
    }

    /// Record an automatic correction candidate `(from -> to)` with full glossary,
    /// safety, case-insensitive conflict, and restart-persistent block guards.
    pub fn record_auto_correction(
        &mut self,
        glossary: &GlossaryConfig,
        from: &str,
        to: &str,
        now_ms: u64,
        promote_threshold: u32,
    ) -> RecordAutoOutcome {
        self.record_auto_correction_with_meta(
            glossary,
            from,
            to,
            LearningSource::LegacyUnknown,
            now_ms,
            unix_now_ms(),
            promote_threshold,
        )
    }

    /// Record a user correction `(from -> to)`. Returns `true` when the pair
    /// reaches `promote_threshold` and should be promoted into the glossary.
    pub fn record_correction(
        &mut self,
        from: &str,
        to: &str,
        now_ms: u64,
        promote_threshold: u32,
    ) -> bool {
        let empty = GlossaryConfig::default();
        self.record_auto_correction(&empty, from, to, now_ms, promote_threshold)
            == RecordAutoOutcome::Promoted
    }

    /// Record a user deleting a spoken filler word. Returns `true` when the count
    /// reaches `promote_threshold` and the filler should be added to `style.remove_fillers`.
    pub fn record_removed_filler(&mut self, filler: &str, promote_threshold: u32) -> bool {
        let trimmed = filler.trim();
        if trimmed.is_empty() {
            return false;
        }
        let threshold = promote_threshold.max(1);
        let entry = self.filler_removals.entry(trimmed.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
        let promoted = *entry >= threshold;
        if promoted {
            self.filler_removals.remove(trimmed);
        }
        promoted
    }

    /// Record a glossary term match for dynamic hotword ranking.
    pub fn record_term_hit(&mut self, term: &str, now_ms: u64) {
        let trimmed = term.trim();
        if trimmed.is_empty() {
            return;
        }
        let entry = self
            .term_usage
            .entry(trimmed.to_owned())
            .or_insert(TermUsage {
                hits: 0,
                last_used_ms: now_ms,
            });
        entry.hits = entry.hits.saturating_add(1);
        entry.last_used_ms = now_ms;
        if self.term_usage.len() > MAX_TERM_USAGE {
            self.prune_oldest_term_usage();
        }
    }

    /// Rank glossary terms by `(hit_count DESC, last_used_ms DESC)`, preserving
    /// original order for unranked/tied terms.
    pub fn rank_terms(&self, terms: &[String]) -> Vec<String> {
        let mut indexed: Vec<(usize, u64, u64, String)> = terms
            .iter()
            .enumerate()
            .map(|(idx, term)| {
                let (hits, last) = self
                    .term_usage
                    .get(term)
                    .map(|u| (u.hits, u.last_used_ms))
                    .unwrap_or((0, 0));
                (idx, hits, last, term.clone())
            })
            .collect();
        indexed.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });
        indexed.into_iter().map(|(_, _, _, t)| t).collect()
    }

    fn prune_oldest_candidate(&mut self) {
        if let Some(oldest_key) = self
            .candidates
            .iter()
            .min_by_key(|(_, v)| (v.count, v.last_seen_ms))
            .map(|(k, _)| k.clone())
        {
            self.candidates.remove(&oldest_key);
        }
    }

    fn prune_oldest_term_usage(&mut self) {
        if let Some(oldest_key) = self
            .term_usage
            .iter()
            .min_by_key(|(_, v)| (v.hits, v.last_used_ms))
            .map(|(k, _)| k.clone())
        {
            self.term_usage.remove(&oldest_key);
        }
    }
}

fn candidate_key(from: &str, to: &str) -> String {
    format!("{from}\u{001f}{to}")
}

/// Return `true` when an active automatic rule does not conflict with manual config.
fn learning_lock_path(path: &Path) -> PathBuf {
    match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => path.with_file_name(format!(".{name}.lock")),
        None => path.with_file_name(".learning.json.lock"),
    }
}

fn manual_allows_active_auto_rule(manual: &GlossaryConfig, from: &str, to: &str) -> bool {
    let nf = normalize_learning_key(from);
    let nt = normalize_learning_key(to);
    for (existing_from, existing_to) in &manual.aliases {
        let ef = normalize_learning_key(existing_from);
        let et = normalize_learning_key(existing_to);
        if ef == nf {
            return false;
        }
        if ef == nt && et == nf {
            return false;
        }
        if et == nf && !(from.eq_ignore_ascii_case(to) && existing_to == to) {
            return false;
        }
        if ef == nt && ef != et {
            return false;
        }
    }
    if manual.terms.iter().any(|t| normalize_learning_key(t) == nf) {
        let exact_term_casing = from.eq_ignore_ascii_case(to)
            && manual.terms.iter().any(|t| t == to)
            && !manual.terms.iter().any(|t| t == from);
        if !exact_term_casing {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotes_after_threshold_and_respects_ignore_list() {
        let mut store = LearningStore::default();
        assert!(!store.record_correction("海普兰", "Hyprland", 100, 2));
        assert!(store.record_correction("海普兰", "Hyprland", 200, 2));
        assert!(store.candidates.is_empty());
        assert_eq!(store.term_usage.get("Hyprland").map(|u| u.hits), Some(1));

        store.ignore_pair("海帕兰", "Hyprland");
        assert!(!store.record_correction("海帕兰", "Hyprland", 300, 1));
    }

    #[test]
    fn ranks_frequently_used_terms_first_and_preserves_ties() {
        let mut store = LearningStore::default();
        store.record_term_hit("Hyprland", 100);
        store.record_term_hit("Hyprland", 200);
        store.record_term_hit("Vivado", 300);
        let terms = vec![
            "Alpha".to_owned(),
            "Vivado".to_owned(),
            "Hyprland".to_owned(),
            "Beta".to_owned(),
        ];
        assert_eq!(
            store.rank_terms(&terms),
            vec!["Hyprland", "Vivado", "Alpha", "Beta"]
        );
    }

    #[test]
    fn roundtrips_atomically_on_disk() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "miaotype-learning-test-{}-{nanos}.json",
            std::process::id()
        ));
        let mut store = LearningStore::default();
        store.record_correction("LMMCP", "llama.cpp", 42, 2);
        store.record_term_hit("Qwen3", 99);
        store.save_atomic(&path).unwrap();

        let loaded = LearningStore::load_or_default(&path);
        assert_eq!(loaded, store);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn protects_existing_terms_manual_aliases_and_case_insensitive_conflicts() {
        let mut glossary = GlossaryConfig {
            terms: vec!["code".to_owned(), "Hyprland".to_owned(), "XDC".to_owned()],
            aliases: BTreeMap::new(),
            ..Default::default()
        };
        glossary
            .aliases
            .insert("维瓦多".to_owned(), "Vivado".to_owned());
        glossary
            .aliases
            .insert("海普兰".to_owned(), "Hyprland".to_owned());

        let mut store = LearningStore::default();

        // Existing glossary term protected (case-insensitive).
        assert_eq!(
            store.check_auto_alias(&glossary, "code", "tool call"),
            AutoAliasDecision::Reject
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "Code", "Code"),
            AutoAliasDecision::Reject
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "Hyprland", "Hyperland"),
            AutoAliasDecision::Reject
        );
        // Casing alignment to an existing declared canonical term is allowed.
        assert_eq!(
            store.check_auto_alias(&glossary, "hyprland", "Hyprland"),
            AutoAliasDecision::Allow
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "xdc", "XDC"),
            AutoAliasDecision::Allow
        );
        // Reject flipping declared term casing backwards.
        assert_eq!(
            store.check_auto_alias(&glossary, "XDC", "xdc"),
            AutoAliasDecision::Reject
        );

        // Existing manual mapping protects same-source (case-insensitive), reverse, and target.
        assert_eq!(
            store.check_auto_alias(&glossary, "维瓦多", "Vivado"),
            AutoAliasDecision::AlreadyMapped
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "维瓦多", "Verilator"),
            AutoAliasDecision::Reject
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "Vivado", "维瓦多"),
            AutoAliasDecision::Reject
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "Vivado", "Verilator"),
            AutoAliasDecision::Reject
        );
        assert_eq!(
            store.check_auto_alias(&glossary, "海普兰", "HyperOS"),
            AutoAliasDecision::Reject
        );
        // Multi-variant mishearing targeting the same canonical term is still allowed.
        assert_eq!(
            store.check_auto_alias(&glossary, "维瓦兜", "Vivado"),
            AutoAliasDecision::Allow
        );

        // Same-source multi-target conflict in pending candidates persists via blocked_sources.
        let empty = GlossaryConfig::default();
        assert_eq!(
            store.record_auto_correction(&empty, "海帕兰", "Hyprland", 10, 2),
            RecordAutoOutcome::Recorded
        );
        assert_eq!(
            store.record_auto_correction(&empty, "海帕兰", "HyperOS", 20, 2),
            RecordAutoOutcome::Conflicted
        );
        assert!(store.candidates.is_empty());
        assert_eq!(
            store.record_auto_correction(&empty, "海帕兰", "Hyprland", 30, 1),
            RecordAutoOutcome::Rejected
        );

        // Reverse conflict in pending candidates blocks both sides (case-insensitive).
        assert_eq!(
            store.record_auto_correction(&empty, "System Verilog", "SystemVerilog", 40, 2),
            RecordAutoOutcome::Recorded
        );
        assert_eq!(
            store.record_auto_correction(&empty, "systemverilog", "System Verilog", 50, 2),
            RecordAutoOutcome::Conflicted
        );
        assert!(store.candidates.is_empty());
        assert!(store.is_source_blocked("System Verilog"));
        assert!(store.is_source_blocked("SystemVerilog"));

        // Consecutive casing alignment (`xdc` -> `XDC` then `Xdc` -> `XDC`) must NOT
        // falsely trigger a reverse conflict when `nf == nt`, and must promote on the 2nd hit.
        assert_eq!(
            store.record_auto_correction(&empty, "xdc", "XDC", 60, 2),
            RecordAutoOutcome::Recorded
        );
        assert_eq!(
            store.record_auto_correction(&empty, "Xdc", "XDC", 70, 2),
            RecordAutoOutcome::Promoted
        );
        assert!(store.candidates.is_empty());
        assert!(!store.is_source_blocked("xdc"));

        // Opposite casing (`XDC` -> `xdc`) against a pending `xdc` -> `XDC` candidate IS a conflict
        // and clears/blocks `xdc`.
        let mut rev_store = LearningStore::default();
        assert_eq!(
            rev_store.record_auto_correction(&empty, "xdc", "XDC", 80, 2),
            RecordAutoOutcome::Recorded
        );
        assert_eq!(
            rev_store.record_auto_correction(&empty, "XDC", "xdc", 90, 2),
            RecordAutoOutcome::Conflicted
        );
        assert!(rev_store.candidates.is_empty());
        assert!(rev_store.is_source_blocked("xdc"));
        assert!(!rev_store.check_manual_alias_suggestion(&empty, "XDC", "xdc"));
    }

    #[test]
    fn case_insensitive_ignore_and_intra_batch_conflicts() {
        let mut store = LearningStore::default();
        store.ignore_pair("System Verilog", "SystemVerilog");
        assert!(store.is_ignored("system verilog", "SYSTEMVERILOG"));
        assert_eq!(
            store.check_auto_alias(
                &GlossaryConfig::default(),
                "system verilog",
                "SystemVerilog"
            ),
            AutoAliasDecision::Reject
        );

        let batch = vec![
            ("海普兰".to_owned(), "Hyprland".to_owned()),
            ("海普兰".to_owned(), "HyperOS".to_owned()),
            ("System Verilog".to_owned(), "SystemVerilog".to_owned()),
            ("systemverilog".to_owned(), "System Verilog".to_owned()),
            ("维瓦多".to_owned(), "Vivado".to_owned()),
            ("xdc".to_owned(), "XDC".to_owned()),
            ("Xdc".to_owned(), "XDC".to_owned()),
        ];
        let conflicts = find_intra_batch_conflicts(&batch);
        assert!(conflicts.contains("海普兰"));
        assert!(conflicts.contains("system verilog"));
        assert!(conflicts.contains("systemverilog"));
        assert!(!conflicts.contains("维瓦多"));
        assert!(
            !conflicts.contains("xdc"),
            "case variants mapping to the same canonical XDC must not conflict"
        );

        // Same-batch opposite casing (`xdc -> XDC` and `XDC -> xdc`) MUST conflict.
        let opposite_casing = vec![
            ("xdc".to_owned(), "XDC".to_owned()),
            ("XDC".to_owned(), "xdc".to_owned()),
        ];
        assert!(find_intra_batch_conflicts(&opposite_casing).contains("xdc"));
    }

    #[test]
    fn p04_separation_conflict_freeze_revoke_ignore_clear_and_corrupt_load() {
        let manual = GlossaryConfig {
            terms: vec!["Vivado".to_owned(), "code".to_owned()],
            aliases: BTreeMap::from([("维瓦多".to_owned(), "Vivado".to_owned())]),
            ..Default::default()
        };
        let mut store = LearningStore::default();

        // Record candidate -> promote to Active with source & Unix wall-clock timestamp.
        assert_eq!(
            store.record_auto_correction_with_meta(
                &manual,
                "海普兰",
                "Hyprland",
                LearningSource::DraftEdit,
                100,
                1_700_000_001_000,
                2
            ),
            RecordAutoOutcome::Recorded
        );
        assert_eq!(
            store.record_auto_correction_with_meta(
                &manual,
                "海普兰",
                "Hyprland",
                LearningSource::ClipboardWatch,
                200,
                1_700_000_002_000,
                2
            ),
            RecordAutoOutcome::Promoted
        );
        assert!(store.candidates.is_empty());
        let rule = store
            .rules
            .values()
            .find(|r| r.from == "海普兰" && r.to == "Hyprland")
            .unwrap();
        assert_eq!(rule.state, LearningRuleState::Active);
        assert_eq!(rule.source, LearningSource::ClipboardWatch);
        assert_eq!(rule.count, 2);
        assert_eq!(rule.last_seen_unix_ms, Some(1_700_000_002_000));

        // Active auto rule overlays via effective_glossary without mutating manual config.
        let eff = store.effective_glossary(&manual);
        assert_eq!(
            eff.aliases.get("海普兰").map(String::as_str),
            Some("Hyprland")
        );
        assert!(!manual.aliases.contains_key("海普兰"));

        // Manual conflict freezes auto rule to Conflict and manual always wins!
        let mut conflicting_manual = manual.clone();
        conflicting_manual
            .aliases
            .insert("海普兰".to_owned(), "HyperOS".to_owned());
        assert!(store.reconcile_with_manual(&conflicting_manual, Some(1_700_000_003_000)));
        assert_eq!(
            store
                .rules
                .values()
                .find(|r| r.from == "海普兰")
                .unwrap()
                .state,
            LearningRuleState::Conflict
        );
        let eff_conflict = store.effective_glossary(&conflicting_manual);
        assert_eq!(
            eff_conflict.aliases.get("海普兰").map(String::as_str),
            Some("HyperOS")
        );

        // Revoke removes Active/Conflict/Candidate, preserves manual, and NEVER hides Ignored!
        assert!(store.revoke_rule("海普兰", None));
        assert!(store.rules.is_empty());
        assert!(store.ignore_rule("海帕兰", "Hyprland", Some(1_700_000_004_000)));
        assert!(
            !store.revoke_rule("海帕兰", Some("Hyprland")),
            "revoke must not delete/hide permanently ignored rules"
        );
        assert!(store.is_ignored("海帕兰", "Hyprland"));
        assert!(
            store
                .rules
                .values()
                .any(|r| r.from == "海帕兰" && r.state == LearningRuleState::Ignored)
        );

        // Clearing auto data removes rules/ignored/fillers/usage while keeping `paused`.
        store.paused = true;
        store.observe_removed_filler("就是说");
        store.clear_auto_data();
        assert!(store.paused);
        assert!(store.rules.is_empty());
        assert!(store.candidates.is_empty());
        assert!(store.ignored_pairs.is_empty());
        assert!(store.filler_removals.is_empty());
        assert!(conflicting_manual.aliases.contains_key("维瓦多"));

        // Legacy candidate without Unix time migrates with LegacyUnknown source and unknown timestamp.
        let legacy_json = r#"{
            "candidates": {
                "昆山\u001fQwen3": { "from": "昆山", "to": "Qwen3", "count": 1, "last_seen_ms": 42 }
            }
        }"#;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let legacy_path = std::env::temp_dir().join(format!(
            "miaotype-legacy-learn-{}-{nanos}.json",
            std::process::id()
        ));
        fs::write(&legacy_path, legacy_json).unwrap();
        let migrated = LearningStore::load_or_error(&legacy_path).unwrap();
        let legacy_rule = migrated.rules.values().next().unwrap();
        assert_eq!(legacy_rule.source, LearningSource::LegacyUnknown);
        assert_eq!(legacy_rule.last_seen_unix_ms, None);
        assert_eq!(format_unix_ms_utc(legacy_rule.last_seen_unix_ms), "未知");
        assert!(format_unix_ms_utc(Some(1_700_000_000_000)).contains("UTC"));

        // Corrupted JSON fails closed on load_or_error.
        fs::write(&legacy_path, "{broken json").unwrap();
        assert!(LearningStore::load_or_error(&legacy_path).is_err());
        let _ = fs::remove_file(&legacy_path);
    }

    #[test]
    fn p13_guards_ambiguous_candidates_stale_promotions_and_partial_success() {
        let empty = GlossaryConfig::default();

        // Peer's exact auto-correction sequence: only `海普兰 -> Hyprland` promotes.
        for (src, dst, want_promoted) in [
            ("海普兰", "Hyprland", true),
            ("明天", "Friday", false),
            ("十五秒", "50s", false),
            ("密码", "FakeExample", false),
            ("取消", "Confirm", false),
            ("明天发布", "Release", false),
            ("code", "tool call", false),
        ] {
            let mut s = LearningStore::default();
            let mut last = RecordAutoOutcome::Rejected;
            for i in 1..=2 {
                last = s.record_auto_correction(&empty, src, dst, i, 2);
            }
            if want_promoted {
                assert_eq!(last, RecordAutoOutcome::Promoted, "{src} -> {dst}");
            } else {
                assert_eq!(last, RecordAutoOutcome::Rejected, "{src} -> {dst}");
            }
        }

        // Ambiguous candidates stay visible with auto_promotable=false and never enter
        // `candidates` or `effective_glossary`.
        let mut s = LearningStore::default();
        for i in 1..=5 {
            assert!(s.record_ambiguous_candidate(
                &empty,
                "code",
                "tool call",
                LearningSource::DraftEdit,
                i,
                1_700_000_000_000 + i
            ));
        }
        assert!(s.candidates.is_empty());
        assert!(!s.effective_glossary(&empty).aliases.contains_key("code"));
        let amb = s.rules.values().next().unwrap();
        assert_eq!(amb.state, LearningRuleState::Candidate);
        assert!(!amb.auto_promotable);
        assert_eq!(amb.count, 5);
        assert!(amb.effective_reason().contains("不会自动晋升"));

        // `observed_events` is strictly in-memory and never serialized to disk.
        assert!(s.mark_observation_seen("draft:1:1"));
        assert!(!s.mark_observation_seen("draft:1:1"));
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("observed_events"));
        assert!(!json.contains("draft:1:1"));

        // Unignore removes BOTH the Ignored rule and its ignored_pairs entry.
        assert!(s.ignore_rule("海帕兰", "Hyprland", Some(1_700_000_000_010)));
        assert!(s.is_ignored("海帕兰", "Hyprland"));
        assert!(s.unignore_rule("海帕兰", "Hyprland"));
        assert!(!s.is_ignored("海帕兰", "Hyprland"));
        assert!(!s.rules.values().any(|r| r.from == "海帕兰"));

        // Locked promotion semantics in isolated temp dir.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("miaotype-p13-learn-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let learn_path = dir.join("learning.json");
        let cfg_path = dir.join("config.toml");
        fs::write(&cfg_path, "").unwrap();

        // 1. Stale promotion after empty/revoked learning.json must fail without touching config.toml.
        LearningStore::default().save_atomic(&learn_path).unwrap();
        assert!(
            LearningStore::promote_rule_as_term(&learn_path, &cfg_path, "海普兰", "Hyprland")
                .is_err()
        );
        assert!(
            LearningStore::promote_rule_always_replace(
                &learn_path,
                &cfg_path,
                "海普兰",
                "Hyprland"
            )
            .is_err()
        );
        assert!(fs::read_to_string(&cfg_path).unwrap().trim().is_empty());

        // 2. `AsTerm` adds to glossary.terms ONLY (no alias) and removes auto rule.
        let mut st = LearningStore::default();
        st.record_auto_correction_with_meta(
            &empty,
            "海普兰",
            "Hyprland",
            LearningSource::DraftEdit,
            1,
            1_700_000_000_001,
            2,
        );
        st.save_atomic(&learn_path).unwrap();
        LearningStore::promote_rule_as_term(&learn_path, &cfg_path, "海普兰", "Hyprland").unwrap();
        let cfg_after_term = Config::from_toml_file(&cfg_path).unwrap();
        assert!(
            cfg_after_term
                .glossary
                .terms
                .contains(&"Hyprland".to_owned())
        );
        assert!(!cfg_after_term.glossary.aliases.contains_key("海普兰"));
        assert!(
            LearningStore::load_or_error(&learn_path)
                .unwrap()
                .rules
                .is_empty()
        );

        // 3. `AlwaysReplace` respects manual priority and never overwrites conflicting manual alias.
        let mut st2 = LearningStore::default();
        st2.record_auto_correction_with_meta(
            &empty,
            "维瓦多",
            "Vivado",
            LearningSource::ClipboardWatch,
            1,
            1_700_000_000_002,
            2,
        );
        st2.save_atomic(&learn_path).unwrap();
        fs::write(
            &cfg_path,
            "[glossary.aliases]\n\"维瓦多\" = \"Verilator\"\n",
        )
        .unwrap();
        let conflict_err =
            LearningStore::promote_rule_always_replace(&learn_path, &cfg_path, "维瓦多", "Vivado")
                .unwrap_err();
        assert!(conflict_err.contains("手动规则优先"));
        let cfg_still_manual = Config::from_toml_file(&cfg_path).unwrap();
        assert_eq!(
            cfg_still_manual
                .glossary
                .aliases
                .get("维瓦多")
                .map(String::as_str),
            Some("Verilator")
        );

        // 4. `AlwaysReplace` on Conflict or Ignored rules is rejected (no silent revival).
        let mut st3 = LearningStore::default();
        st3.ignore_rule("海帕兰", "Hyprland", Some(1_700_000_000_003));
        st3.save_atomic(&learn_path).unwrap();
        assert!(
            LearningStore::promote_rule_always_replace(
                &learn_path,
                &cfg_path,
                "海帕兰",
                "Hyprland"
            )
            .is_err()
        );

        // 5. `AlwaysReplace` on ambiguous (`auto_promotable=false`) candidate is rejected in core
        //    (matching both UIs), while `AsTerm` remains allowed (term hint only, no alias).
        let mut st4 = LearningStore::default();
        assert!(st4.record_ambiguous_candidate(
            &empty,
            "code",
            "tool call",
            LearningSource::DraftEdit,
            1,
            1_700_000_000_004
        ));
        st4.save_atomic(&learn_path).unwrap();
        let cfg_amb_path = dir.join("config_amb.toml");
        fs::write(&cfg_amb_path, "").unwrap();
        let amb_err = LearningStore::promote_rule_always_replace(
            &learn_path,
            &cfg_amb_path,
            "code",
            "tool call",
        )
        .unwrap_err();
        assert!(amb_err.contains("歧义候选"));
        assert!(fs::read_to_string(&cfg_amb_path).unwrap().trim().is_empty());

        LearningStore::promote_rule_as_term(&learn_path, &cfg_amb_path, "code", "tool call")
            .unwrap();
        let cfg_amb = Config::from_toml_file(&cfg_amb_path).unwrap();
        assert!(cfg_amb.glossary.terms.contains(&"tool call".to_owned()));
        assert!(!cfg_amb.glossary.aliases.contains_key("code"));
        assert!(
            LearningStore::load_or_error(&learn_path)
                .unwrap()
                .rules
                .is_empty()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn p22_style_adaptations_respect_allowlist_overrides_reset_and_visibility() {
        let mut store = LearningStore::default();
        store.observe_removed_filler("就是");
        store.observe_removed_filler("我觉得");
        store.observe_layout_preference("split_paragraph");

        // Unadopted observations MUST NOT change effective style.
        let base = StyleConfig::default();
        let unadopted = store.apply_style_adaptation(&base);
        assert!(unadopted.adapted_fillers.is_empty());
        assert!(unadopted.adapted_layouts.is_empty());

        // Reject arbitrary non-filler strings & unobserved stale words/layouts.
        assert!(!store.adopt_filler_adaptation("不要", FillerAdaptLevel::Light));
        assert!(!store.adopt_filler_adaptation("staging", FillerAdaptLevel::Strong));
        assert!(!store.adopt_observed_filler("然后", FillerAdaptLevel::Light));
        assert!(!store.adopt_observed_layout("format_list"));
        assert!(!store.adopt_observed_layout("bogus_layout"));

        // Adopt observed allowlisted fillers and mutually exclusive layout preferences.
        assert!(store.adopt_observed_filler("就是", FillerAdaptLevel::Light));
        assert!(store.adopt_observed_filler("我觉得", FillerAdaptLevel::Strong));
        assert!(store.adopt_layout_adaptation("split_paragraph"));
        assert!(store.adopt_layout_adaptation("merge_paragraph"));
        assert_eq!(store.adapted_layouts, vec!["merge_paragraph".to_owned()]);

        // Active under default local settings.
        let layered = store.apply_style_adaptation(&base);
        assert_eq!(layered.adapted_fillers.len(), 2);
        assert_eq!(layered.adapted_layouts, vec!["merge_paragraph".to_owned()]);

        // Explicit overrides ALWAYS win.
        let verbatim = StyleConfig {
            conciseness: Conciseness::Verbatim,
            ..base.clone()
        };
        assert!(
            store
                .apply_style_adaptation(&verbatim)
                .adapted_fillers
                .is_empty()
        );
        let fix_only = StyleConfig {
            fix_only_mode: true,
            ..base.clone()
        };
        let fix_eff = store.apply_style_adaptation(&fix_only);
        assert!(fix_eff.adapted_fillers.is_empty());
        assert!(fix_eff.adapted_layouts.is_empty());
        let no_fillers = StyleConfig {
            clean_fillers: false,
            ..base.clone()
        };
        assert!(
            store
                .apply_style_adaptation(&no_fillers)
                .adapted_fillers
                .is_empty()
        );
        let no_fmt = StyleConfig {
            semantic_formatting: false,
            ..base.clone()
        };
        assert!(
            store
                .apply_style_adaptation(&no_fmt)
                .adapted_layouts
                .is_empty()
        );
        let keep_word = StyleConfig {
            keep_words: vec!["就是".to_owned()],
            ..base.clone()
        };
        assert!(
            !store
                .apply_style_adaptation(&keep_word)
                .adapted_fillers
                .iter()
                .any(|(w, _)| w == "就是")
        );

        // Manual `remove_fillers` override keeps ALREADY-ADOPTED filler visible & revocable.
        let manual_override = StyleConfig {
            remove_fillers: vec!["就是".to_owned()],
            ..base.clone()
        };
        let suggestions = store.build_style_suggestions(&manual_override);
        let jiushi = suggestions
            .iter()
            .find(|s| s.kind == "filler" && s.key == "就是")
            .expect("already-adopted filler must stay visible when overridden manually");
        assert!(jiushi.adopted);
        assert!(jiushi.overridden_by_setting);
        assert!(
            jiushi
                .override_note
                .as_deref()
                .is_some_and(|n| n.contains("手动 remove_fillers"))
        );

        // One-click reset clears ONLY adaptations, keeping observation counts.
        assert!(store.reset_style_adaptations());
        assert!(store.adapted_fillers.is_empty());
        assert!(store.adapted_layouts.is_empty());
        assert_eq!(store.filler_removals.get("就是"), Some(&1));
        assert_eq!(store.layout_preferences.get("split_paragraph"), Some(&1));
    }
}
