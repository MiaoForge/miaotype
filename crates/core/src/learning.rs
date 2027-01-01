//! Privacy-safe local learning store for correction candidate counting,
//! auto-promotion into the user glossary, and dynamic hotword ranking.
//!
//! Strictly stores only `(mishearing -> target)` pairs, hit counts, and
//! timestamps — NEVER raw transcripts, audio, or window titles.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Default number of times a `(from -> to)` edit must be observed before
/// automatically promoting it into `glossary.aliases` and `glossary.terms`.
pub const DEFAULT_AUTO_PROMOTE_THRESHOLD: u32 = 2;

const MAX_CANDIDATES: usize = 256;
const MAX_TERM_USAGE: usize = 512;
const MAX_IGNORED_PAIRS: usize = 256;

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningStore {
    #[serde(default)]
    pub candidates: BTreeMap<String, CandidateEntry>,
    #[serde(default)]
    pub filler_removals: BTreeMap<String, u32>,
    #[serde(default)]
    pub term_usage: BTreeMap<String, TermUsage>,
    #[serde(default)]
    pub ignored_pairs: Vec<(String, String)>,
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
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save_atomic(&self, path: &Path) -> Result<(), String> {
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
        Ok(())
    }

    pub fn is_ignored(&self, from: &str, to: &str) -> bool {
        self.ignored_pairs.iter().any(|(f, t)| f == from && t == to)
    }

    pub fn ignore_pair(&mut self, from: impl Into<String>, to: impl Into<String>) {
        let from = from.into();
        let to = to.into();
        let key = candidate_key(&from, &to);
        self.candidates.remove(&key);
        if !self.is_ignored(&from, &to) {
            if self.ignored_pairs.len() >= MAX_IGNORED_PAIRS {
                self.ignored_pairs.remove(0);
            }
            self.ignored_pairs.push((from, to));
        }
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
        if self.is_ignored(from, to) {
            return false;
        }
        let threshold = promote_threshold.max(1);
        let key = candidate_key(from, to);
        let entry = self
            .candidates
            .entry(key.clone())
            .or_insert_with(|| CandidateEntry {
                from: from.to_owned(),
                to: to.to_owned(),
                count: 0,
                last_seen_ms: now_ms,
            });
        entry.count = entry.count.saturating_add(1);
        entry.last_seen_ms = now_ms;
        let promoted = entry.count >= threshold;
        if promoted {
            self.candidates.remove(&key);
            self.record_term_hit(to, now_ms);
        } else if self.candidates.len() > MAX_CANDIDATES {
            self.prune_oldest_candidate();
        }
        promoted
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
}
