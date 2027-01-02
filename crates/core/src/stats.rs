//! Privacy-safe local usage statistics aggregated strictly by calendar date.
//!
//! Stores only daily session counts, output character counts, and audio duration.
//! Never records transcripts, audio samples, window titles, or credentials.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Typing speed baseline (characters per minute) used to estimate saved time.
pub const BASELINE_TYPING_CHARS_PER_MIN: u64 = 45;

/// Aggregated statistics for a single local calendar day (`YYYY-MM-DD`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyStat {
    pub date: String,
    pub sessions: u64,
    pub chars: u64,
    pub audio_ms: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Collection of privacy-safe daily usage counters and polish outcome reason codes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStats {
    #[serde(default)]
    pub days: BTreeMap<String, DailyStat>,
    /// Aggregate counts keyed strictly by static polish reason code (`polished`, `timeout`, ...).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub polish_counts: BTreeMap<String, u64>,
    /// Aggregate Layer 2 polishing wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub polish_total_ms: u64,
}

impl UsageStats {
    /// Record one Layer 2 polishing outcome by static reason code and elapsed milliseconds.
    pub fn record_polish_outcome(&mut self, reason_code: &str, elapsed_ms: u64) {
        if reason_code.is_empty() {
            return;
        }
        let count = self
            .polish_counts
            .entry(reason_code.to_owned())
            .or_insert(0);
        *count = count.saturating_add(1);
        self.polish_total_ms = self.polish_total_ms.saturating_add(elapsed_ms);
    }

    /// Record one completed non-empty dictation draft.
    pub fn record_dictation(&mut self, date: &str, chars: u64, audio_ms: u64) {
        if chars == 0 {
            return;
        }
        let entry = self
            .days
            .entry(date.to_owned())
            .or_insert_with(|| DailyStat {
                date: date.to_owned(),
                sessions: 0,
                chars: 0,
                audio_ms: 0,
            });
        entry.sessions = entry.sessions.saturating_add(1);
        entry.chars = entry.chars.saturating_add(chars);
        entry.audio_ms = entry.audio_ms.saturating_add(audio_ms);
    }

    pub fn today_chars(&self, today: &str) -> u64 {
        self.days.get(today).map_or(0, |d| d.chars)
    }

    pub fn total_chars(&self) -> u64 {
        self.days
            .values()
            .fold(0u64, |acc, d| acc.saturating_add(d.chars))
    }

    pub fn total_sessions(&self) -> u64 {
        self.days
            .values()
            .fold(0u64, |acc, d| acc.saturating_add(d.sessions))
    }

    pub fn total_audio_ms(&self) -> u64 {
        self.days
            .values()
            .fold(0u64, |acc, d| acc.saturating_add(d.audio_ms))
    }

    /// Estimated seconds saved relative to typing at 45 chars/min minus speaking time.
    pub fn estimated_saved_secs(&self) -> u64 {
        let typing_secs = self.total_chars().saturating_mul(60) / BASELINE_TYPING_CHARS_PER_MIN;
        let speaking_secs = self.total_audio_ms() / 1_000;
        typing_secs.saturating_sub(speaking_secs)
    }

    /// Estimated whole minutes saved.
    pub fn estimated_saved_minutes(&self) -> u64 {
        self.estimated_saved_secs() / 60
    }

    /// Return chronological `(YYYY-MM-DD, chars)` entries for the 7 days ending on `today`.
    pub fn last_7_days(&self, today: &str) -> Vec<(String, u64)> {
        let Some((y, m, d)) = parse_ymd(today) else {
            return Vec::new();
        };
        let end_day = days_from_civil(y, m, d);
        ((end_day - 6)..=end_day)
            .map(|day| {
                let (cy, cm, cd) = civil_from_days(day);
                let key = format!("{cy:04}-{cm:02}-{cd:02}");
                let chars = self.days.get(&key).map_or(0, |s| s.chars);
                (key, chars)
            })
            .collect()
    }

    /// Load stats from disk; missing files yield an empty [`UsageStats`].
    pub fn load_from_file(path: &Path) -> Result<Self, io::Error> {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        serde_json::from_str(&raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
    }

    /// Atomically persist stats JSON via a same-directory temp file and `rename`.
    pub fn save_to_file_atomic(&self, path: &Path) -> Result<(), io::Error> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_vec_pretty(self)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("stats.json");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path =
            path.with_file_name(format!(".{file_name}.tmp.{}.{nanos}", std::process::id()));

        let write_res = (|| -> io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(())
    }
}

/// Resolve the default stats file path (`$XDG_DATA_HOME/miaotype/stats.json` or
/// `~/.local/share/miaotype/stats.json`).
pub fn default_stats_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("miaotype").join("stats.json"));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("miaotype")
                .join("stats.json")
        })
}

/// Return the current local calendar date formatted as `YYYY-MM-DD`.
///
/// Uses the OS `date` command to respect local timezone/DST without extra dependencies,
/// falling back to UTC date math if unavailable.
pub fn today_local_date_string() -> String {
    if let Ok(output) = Command::new("date").arg("+%Y-%m-%d").output()
        && output.status.success()
        && let Ok(text) = String::from_utf8(output.stdout)
    {
        let trimmed = text.trim();
        if parse_ymd(trimmed).is_some() {
            return trimmed.to_owned();
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_ymd(s: &str) -> Option<(i32, u32, u32)> {
    let mut parts = s.split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) {
        return None;
    }
    let max_d = days_in_month(y, m);
    if !(1..=max_d).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm (inverse of [`days_from_civil`]).
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_7_days_handles_month_year_and_leap_boundaries() {
        let mut stats = UsageStats::default();
        stats.record_dictation("2024-02-28", 10, 2_000);
        stats.record_dictation("2024-02-29", 20, 3_000);
        stats.record_dictation("2024-03-02", 30, 4_000);

        let leap = stats.last_7_days("2024-03-02");
        let dates: Vec<&str> = leap.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(
            dates,
            vec![
                "2024-02-25",
                "2024-02-26",
                "2024-02-27",
                "2024-02-28",
                "2024-02-29",
                "2024-03-01",
                "2024-03-02",
            ]
        );
        assert_eq!(leap[3].1, 10);
        assert_eq!(leap[4].1, 20);
        assert_eq!(leap[6].1, 30);

        let non_leap = stats.last_7_days("2025-03-02");
        assert!(non_leap.iter().any(|(d, _)| d == "2025-02-28"));
        assert!(!non_leap.iter().any(|(d, _)| d == "2025-02-29"));

        let year_roll = stats.last_7_days("2027-01-02");
        assert_eq!(year_roll[0].0, "2026-12-27");
        assert_eq!(year_roll[6].0, "2027-01-02");
    }

    #[test]
    fn computes_totals_and_estimated_saved_time_with_floor_at_zero() {
        let mut stats = UsageStats::default();
        // 90 chars -> 120s typing at 45 chars/min, minus 30s speaking = 90s saved.
        stats.record_dictation("2026-12-30", 45, 10_000);
        stats.record_dictation("2026-12-31", 45, 20_000);
        // Zero-char entry ignored.
        stats.record_dictation("2026-12-31", 0, 5_000);

        assert_eq!(stats.today_chars("2026-12-31"), 45);
        assert_eq!(stats.total_chars(), 90);
        assert_eq!(stats.total_sessions(), 2);
        assert_eq!(stats.estimated_saved_secs(), 90);
        assert_eq!(stats.estimated_saved_minutes(), 1);

        // Slow speech exceeding typing baseline clamps saved time to 0.
        let mut slow = UsageStats::default();
        slow.record_dictation("2026-12-31", 15, 60_000);
        assert_eq!(slow.estimated_saved_secs(), 0);
        assert_eq!(slow.estimated_saved_minutes(), 0);
    }

    #[test]
    fn atomic_save_and_load_contain_only_numeric_aggregates() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "miaotype-stats-test-{}-{nanos}",
            std::process::id()
        ));
        let path = dir.join("nested").join("stats.json");

        assert_eq!(
            UsageStats::load_from_file(&path).unwrap(),
            UsageStats::default()
        );

        let mut stats = UsageStats::default();
        stats.record_dictation("2026-12-31", 120, 18_000);
        stats.save_to_file_atomic(&path).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let day_obj = json["days"]["2026-12-31"].as_object().unwrap();
        assert_eq!(day_obj.len(), 4);
        assert!(day_obj.contains_key("date"));
        assert!(day_obj.contains_key("sessions"));
        assert!(day_obj.contains_key("chars"));
        assert!(day_obj.contains_key("audio_ms"));

        let loaded = UsageStats::load_from_file(&path).unwrap();
        assert_eq!(loaded, stats);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn today_local_date_string_is_valid_ymd() {
        let today = today_local_date_string();
        assert_eq!(today.len(), 10);
        assert!(parse_ymd(&today).is_some(), "invalid date: {today}");
    }
}
