//! P2.1 offline real-WAV ASR experiment harness.
//!
//! Compares four strategies on the exact same WAV manifest, threads, and cold/warm state:
//! - `fast`: single pass with no hotwords.
//! - `balanced`: single pass with the current conservative hotword cap (default 3).
//! - `high_accuracy`: two passes (balanced hotwords + no hotwords) with conservative
//!   reference-free diff reconciliation.
//! - `adaptive`: balanced hotwords first, triggering a no-hotword second pass ONLY
//!   when an explicit, explainable signal fires (no fabricated confidence scores).
//!
//! Output strictly omits transcripts, reference text, audio paths, model/lib paths,
//! and user-supplied `id`/`category` strings (uses 1-based opaque `case_index`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use miaotype_asr::{
    AsrBackendCapabilities, AsrError, SherpaQwen3AsrEngine, SherpaQwen3Config,
    qwen3_asr_capabilities, read_wav_pcm16_mono_16k,
};
use miaotype_core::{
    DictationScene, GlossaryConfig, RiskKind, assess_risk, detect_hotword_list_echo,
    select_hotwords,
};
use serde::{Deserialize, Serialize};

use crate::metrics::{levenshtein_chars, percentile_nearest_rank};

/// Default conservative hotword cap matching P1.1 Qwen3-ASR 0.6B INT8 protection.
pub const DEFAULT_P2_HOTWORD_BUDGET: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P2Mode {
    Fast,
    Balanced,
    HighAccuracy,
    Adaptive,
}

impl P2Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::HighAccuracy => "high_accuracy",
            Self::Adaptive => "adaptive",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "fast" => Some(Self::Fast),
            "balanced" => Some(Self::Balanced),
            "high_accuracy" => Some(Self::HighAccuracy),
            "adaptive" => Some(Self::Adaptive),
            _ => None,
        }
    }

    pub fn all() -> Vec<Self> {
        vec![
            Self::Fast,
            Self::Balanced,
            Self::HighAccuracy,
            Self::Adaptive,
        ]
    }
}

/// JSONL manifest row for real-WAV P2.1 benchmarking.
///
/// Relative `audio_wav` paths resolve against the manifest's parent directory.
#[derive(Debug, Clone, Deserialize)]
pub struct P2ManifestEntry {
    /// Kept optional/ignored in output reports so user text can never leak via IDs.
    #[serde(default)]
    #[allow(dead_code)]
    pub id: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub category: String,
    #[serde(default)]
    pub scene: Option<DictationScene>,
    pub audio_wav: PathBuf,
    pub reference: String,
    #[serde(default)]
    pub expected_terms: Vec<String>,
    #[serde(default)]
    pub forbidden_terms: Vec<String>,
    /// Optional explicit hotwords; when omitted, conservative scene hotwords are selected.
    #[serde(default)]
    pub hotwords: Vec<String>,
}

/// Loaded in-memory audio clip ready for fair repeated benchmarking.
#[derive(Debug, Clone)]
pub struct LoadedWavCase {
    /// 1-based opaque manifest index (never echoes user-supplied `id`/`category`).
    pub case_index: usize,
    #[allow(dead_code)]
    pub scene: DictationScene,
    pub reference: String,
    pub expected_terms: Vec<String>,
    pub forbidden_terms: Vec<String>,
    pub hotwords: Vec<String>,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
    pub duration_ms: u64,
    pub rms: f32,
    pub load_error: Option<&'static str>,
}

/// Opaque configuration for running a P2.1 benchmark.
#[derive(Debug, Clone)]
pub struct P2BenchOptions {
    pub modes: Vec<P2Mode>,
    pub hotword_budget: usize,
    pub warm_iters: usize,
    pub max_secs: Option<u64>,
    pub threads: u32,
}

/// Loaded engine interface allowing offline fake-engine regression testing.
pub trait BenchRecognizer: Send {
    fn transcribe(&self, sample_rate: u32, pcm: &[f32]) -> Result<String, AsrError>;
    fn runtime_version(&self) -> Option<String> {
        None
    }
}

pub trait BenchEngineFactory {
    fn capabilities(&self) -> AsrBackendCapabilities;
    fn load(&self, hotwords: &[String]) -> Result<Box<dyn BenchRecognizer>, AsrError>;
}

struct SherpaRecognizerAdapter {
    inner: SherpaQwen3AsrEngine,
}

impl BenchRecognizer for SherpaRecognizerAdapter {
    fn transcribe(&self, sample_rate: u32, pcm: &[f32]) -> Result<String, AsrError> {
        self.inner.transcribe_with_sample_rate(sample_rate, pcm)
    }

    fn runtime_version(&self) -> Option<String> {
        Some(self.inner.runtime_version().to_owned())
    }
}

pub struct SherpaBenchFactory {
    pub model_dir: PathBuf,
    pub runtime_lib: PathBuf,
    pub num_threads: u32,
}

impl BenchEngineFactory for SherpaBenchFactory {
    fn capabilities(&self) -> AsrBackendCapabilities {
        qwen3_asr_capabilities()
    }

    fn load(&self, hotwords: &[String]) -> Result<Box<dyn BenchRecognizer>, AsrError> {
        let engine = SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
            model_dir: self.model_dir.clone(),
            runtime_lib: Some(self.runtime_lib.clone()),
            num_threads: self.num_threads,
            hotwords: hotwords.to_vec(),
        })?;
        Ok(Box::new(SherpaRecognizerAdapter { inner: engine }))
    }
}

/// Non-sensitive per-case benchmark outcome (contains NO transcript, reference, path, or user ID).
#[derive(Debug, Clone, Serialize)]
pub struct P2CaseOutcome {
    pub case_index: usize,
    pub iter: usize,
    pub duration_ms: u64,
    pub edit_distance: usize,
    pub exact_match: bool,
    pub expected_term_hits: usize,
    pub expected_term_total: usize,
    pub forbidden_term_hits: usize,
    pub suspected_hotword_echo: bool,
    pub second_pass_triggered: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trigger_reasons: Vec<&'static str>,
    pub reconciliation: &'static str,
    pub needs_review: bool,
    pub pass1_ms: Option<u64>,
    pub pass2_ms: Option<u64>,
    pub total_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
}

/// Aggregate result for one benchmark mode.
#[derive(Debug, Clone, Serialize)]
pub struct P2ModeSummary {
    pub mode: String,
    pub total_runs: usize,
    pub valid_runs: usize,
    pub error_count: usize,
    pub exact_matches: usize,
    pub exact_match_rate: Option<f64>,
    pub avg_edit_distance: Option<f64>,
    pub expected_term_hits: usize,
    pub expected_term_total: usize,
    pub term_accuracy: Option<f64>,
    pub forbidden_term_hits: usize,
    pub hotword_echo_count: usize,
    pub needs_review_count: usize,
    pub second_pass_count: usize,
    pub trigger_reason_counts: BTreeMap<String, usize>,
    /// Recognizer construction latency in ms (separate from `cold_first_ms` inference latency).
    pub load_ms: Option<u64>,
    /// Lazy second-pass recognizer construction latency in ms, if loaded.
    pub second_pass_load_ms: Option<u64>,
    /// Inference latency of the very first sample (`iter == 0, first valid sample`).
    pub cold_first_ms: Option<u64>,
    /// Latency percentiles across remaining samples of `iter == 0` (excluding `cold_first_ms`).
    pub first_iter_p50_ms: Option<u64>,
    pub first_iter_p95_ms: Option<u64>,
    /// Strictly warm repeated iterations (`iter >= 1` only; `None` when `warm_iters == 1`).
    pub warm_p50_ms: Option<u64>,
    pub warm_p95_ms: Option<u64>,
    pub rss_before_load_kb: Option<u64>,
    pub rss_after_load_kb: Option<u64>,
    /// Process-cumulative `VmHWM` from `/proc/self/status` (NOT isolated per mode).
    pub process_peak_rss_kb: Option<u64>,
    pub aborted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<&'static str>,
    pub cases: Vec<P2CaseOutcome>,
}

/// Complete privacy-safe P2.1 benchmark report.
#[derive(Debug, Clone, Serialize)]
pub struct P2BenchReport {
    pub benchmark: &'static str,
    pub offline_only: bool,
    pub threads: u32,
    pub hotword_budget: usize,
    pub warm_iters: usize,
    pub total_manifest_cases: usize,
    pub memory_scope: &'static str,
    pub runtime_version: Option<String>,
    pub backend_capabilities: AsrBackendCapabilities,
    pub modes: Vec<P2ModeSummary>,
}

impl P2BenchReport {
    pub fn has_failures(&self) -> bool {
        self.modes
            .iter()
            .any(|m| m.aborted || m.error_count > 0 || m.valid_runs == 0)
    }
}

/// Load manifest JSONL entries and resolve relative WAV paths against the manifest directory.
pub fn load_p2_manifest(
    manifest_path: &Path,
    hotword_budget: usize,
) -> Result<Vec<LoadedWavCase>, String> {
    let raw = fs::read_to_string(manifest_path)
        .map_err(|_| "failed to read P2 manifest file".to_owned())?;
    let base_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = Vec::new();
    let mut case_index = 0usize;

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let entry: P2ManifestEntry = serde_json::from_str(trimmed)
            .map_err(|_| format!("invalid JSONL manifest entry at line {}", idx + 1))?;
        case_index += 1;
        let scene = entry.scene.unwrap_or(DictationScene::General);
        let hotwords = resolve_case_hotwords(scene, &entry.hotwords, hotword_budget);
        let wav_path = if entry.audio_wav.is_absolute() {
            entry.audio_wav
        } else {
            base_dir.join(entry.audio_wav)
        };
        match read_wav_pcm16_mono_16k(&wav_path) {
            Ok(wav) => {
                let duration_ms = if wav.sample_rate == 0 {
                    0
                } else {
                    (wav.samples.len() as u64).saturating_mul(1_000) / wav.sample_rate as u64
                };
                let rms = compute_rms(&wav.samples);
                out.push(LoadedWavCase {
                    case_index,
                    scene,
                    reference: entry.reference,
                    expected_terms: entry.expected_terms,
                    forbidden_terms: entry.forbidden_terms,
                    hotwords,
                    sample_rate: wav.sample_rate,
                    samples: wav.samples,
                    duration_ms,
                    rms,
                    load_error: None,
                });
            }
            Err(_) => {
                out.push(LoadedWavCase {
                    case_index,
                    scene,
                    reference: entry.reference,
                    expected_terms: entry.expected_terms,
                    forbidden_terms: entry.forbidden_terms,
                    hotwords,
                    sample_rate: 16_000,
                    samples: Vec::new(),
                    duration_ms: 0,
                    rms: 0.0,
                    load_error: Some("wav_read_error"),
                });
            }
        }
    }
    Ok(out)
}

fn resolve_case_hotwords(scene: DictationScene, explicit: &[String], budget: usize) -> Vec<String> {
    if budget == 0 {
        return Vec::new();
    }
    let glossary = if explicit.is_empty() {
        GlossaryConfig {
            scene,
            hotword_budget: budget,
            ..Default::default()
        }
    } else {
        GlossaryConfig {
            scene,
            terms: explicit.to_vec(),
            hotword_budget: budget,
            ..Default::default()
        }
    };
    select_hotwords(&glossary, None, scene, None, budget)
}

fn collect_mode_hotwords(cases: &[LoadedWavCase], budget: usize) -> Vec<String> {
    if budget == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for c in cases {
        for hw in &c.hotwords {
            if !out.iter().any(|existing: &String| existing == hw) {
                out.push(hw.clone());
                if out.len() >= budget {
                    return out;
                }
            }
        }
    }
    out
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

/// Count expected/forbidden terms with ASCII case-insensitivity and longest-first
/// non-overlapping masking so `T3 Code` is never double-counted as standalone `code`.
pub fn count_terms_masked_ci(text: &str, terms: &[String]) -> (usize, usize) {
    if terms.is_empty() {
        return (0, 0);
    }
    let text_lower: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut used = vec![false; text_lower.len()];
    let mut order: Vec<(usize, &str)> = terms
        .iter()
        .enumerate()
        .map(|(i, s)| (i, s.as_str()))
        .collect();
    order.sort_by(|a, b| {
        b.1.chars()
            .count()
            .cmp(&a.1.chars().count())
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut hit_flags = vec![false; terms.len()];
    for (orig_idx, term) in order {
        let needle: Vec<char> = term
            .trim()
            .chars()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if needle.is_empty() || needle.len() > text_lower.len() {
            continue;
        }
        let is_ascii = needle.iter().all(|c| c.is_ascii());
        let mut i = 0usize;
        while i + needle.len() <= text_lower.len() {
            let end = i + needle.len();
            let overlaps = used[i..end].iter().any(|&u| u);
            let matched = !overlaps && text_lower[i..end] == needle[..];
            let boundary_ok = if matched && is_ascii {
                let prev_ok = i == 0
                    || !(text_lower[i - 1].is_ascii_alphanumeric() || text_lower[i - 1] == '_');
                let next_ok = end == text_lower.len()
                    || !(text_lower[end].is_ascii_alphanumeric() || text_lower[end] == '_');
                prev_ok && next_ok
            } else {
                matched
            };
            if boundary_ok {
                hit_flags[orig_idx] = true;
                for slot in &mut used[i..end] {
                    *slot = true;
                }
                break;
            }
            i += 1;
        }
    }

    let hits = hit_flags.into_iter().filter(|&h| h).count();
    (hits, terms.len())
}

/// Count total masked occurrences of `forbidden_terms` (case-insensitive for ASCII).
pub fn count_forbidden_terms_ci(text: &str, terms: &[String]) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let text_lower: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut order: Vec<&str> = terms.iter().map(String::as_str).collect();
    order.sort_by_key(|a| std::cmp::Reverse(a.chars().count()));
    let mut used = vec![false; text_lower.len()];
    let mut total = 0usize;
    for term in order {
        let needle: Vec<char> = term
            .trim()
            .chars()
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if needle.is_empty() || needle.len() > text_lower.len() {
            continue;
        }
        let is_ascii = needle.iter().all(|c| c.is_ascii());
        let mut i = 0usize;
        while i + needle.len() <= text_lower.len() {
            let end = i + needle.len();
            let overlaps = used[i..end].iter().any(|&u| u);
            let matched = !overlaps && text_lower[i..end] == needle[..];
            let boundary_ok = if matched && is_ascii {
                let prev_ok = i == 0
                    || !(text_lower[i - 1].is_ascii_alphanumeric() || text_lower[i - 1] == '_');
                let next_ok = end == text_lower.len()
                    || !(text_lower[end].is_ascii_alphanumeric() || text_lower[end] == '_');
                prev_ok && next_ok
            } else {
                matched
            };
            if boundary_ok {
                total += 1;
                for slot in &mut used[i..end] {
                    *slot = true;
                }
                i = end;
            } else {
                i += 1;
            }
        }
    }
    total
}

/// Explicit, explainable, non-fabricated triggers for adaptive second pass.
pub fn adaptive_trigger_reasons(
    pass1_text: &str,
    hotwords: &[String],
    duration_ms: u64,
    rms: f32,
) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    let trimmed = pass1_text.trim();
    if trimmed.is_empty() && duration_ms >= 300 && rms >= 0.005 {
        reasons.push("empty_or_whitespace");
    }
    if !hotwords.is_empty() && detect_hotword_list_echo(trimmed, hotwords) {
        reasons.push("suspected_hotword_echo");
    }
    if duration_ms >= 1_500 && !trimmed.is_empty() {
        let chars_per_sec = trimmed.chars().count() as f64 / (duration_ms as f64 / 1_000.0);
        if chars_per_sec > 12.0 || (rms >= 0.01 && chars_per_sec < 0.5) {
            reasons.push("abnormal_char_rate");
        }
    }
    if has_degenerate_repetition(trimmed) {
        reasons.push("excessive_repetition");
    }
    reasons
}

fn has_degenerate_repetition(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 8 {
        return false;
    }
    let mut run = 1usize;
    for i in 1..chars.len() {
        if chars[i] == chars[i - 1] && !chars[i].is_whitespace() {
            run += 1;
            if run >= 8 {
                return true;
            }
        } else {
            run = 1;
        }
    }
    for len in 2..=6 {
        if chars.len() < len * 4 {
            continue;
        }
        for i in 0..=chars.len() - len * 4 {
            let chunk = &chars[i..i + len];
            if chunk.iter().all(|c| c.is_whitespace()) {
                continue;
            }
            if (1..4).all(|k| &chars[i + k * len..i + (k + 1) * len] == chunk) {
                return true;
            }
        }
    }
    false
}

/// Conservative reference-free reconciliation between Pass 1 (hotword-biased) and
/// Pass 2 (no hotwords). NEVER peeks at the ground-truth reference!
pub fn reconcile_two_passes<'a>(
    pass1: &'a str,
    pass2: &'a str,
    hotwords: &[String],
) -> (&'a str, &'static str, bool) {
    let p1 = pass1.trim();
    let p2 = pass2.trim();
    if p1 == p2 {
        return (p1, "agreement", false);
    }
    if p2.is_empty() && !p1.is_empty() {
        return (p1, "pass2_empty_keep_pass1", true);
    }
    if p1.is_empty() && !p2.is_empty() {
        return (p2, "pass1_empty_fallback", true);
    }
    if !hotwords.is_empty()
        && detect_hotword_list_echo(p1, hotwords)
        && !detect_hotword_list_echo(p2, hotwords)
    {
        return (p2, "pass1_hotword_echo_fallback", true);
    }
    let non_ident_risk = assess_risk(p2, p1)
        .findings()
        .iter()
        .any(|f| f.kind != RiskKind::IdentifierChanged);
    if non_ident_risk {
        // Without calibrated confidence/evidence, never blindly discard the balanced
        // primary pass on a meaning conflict; keep Pass 1 and route to review.
        return (p1, "pass_conflict_keep_pass1_review", true);
    }
    (p1, "pass_diff_marked_review", true)
}

#[derive(Debug, Clone, Copy, Default)]
struct ProcMemory {
    vm_rss_kb: Option<u64>,
    vm_hwm_kb: Option<u64>,
}

fn read_proc_memory_kb() -> ProcMemory {
    let Ok(raw) = fs::read_to_string("/proc/self/status") else {
        return ProcMemory::default();
    };
    let mut mem = ProcMemory::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            mem.vm_rss_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            mem.vm_hwm_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
    }
    mem
}

fn should_abort(cancel: &AtomicBool, deadline: Option<Instant>) -> Option<&'static str> {
    if cancel.load(Ordering::Acquire) {
        return Some("cancelled");
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Some("timeout");
    }
    None
}

/// Run the P2.1 offline benchmark across the requested modes.
pub fn run_p2_benchmark(
    cases: &[LoadedWavCase],
    factory: &dyn BenchEngineFactory,
    opts: &P2BenchOptions,
    cancel: &AtomicBool,
) -> P2BenchReport {
    let deadline = opts
        .max_secs
        .and_then(|s| Instant::now().checked_add(Duration::from_secs(s)));
    let mode_hotwords = collect_mode_hotwords(cases, opts.hotword_budget);
    let mut runtime_version: Option<String> = None;
    let mut mode_summaries = Vec::new();

    for &mode in &opts.modes {
        let summary = run_single_mode(
            mode,
            cases,
            &mode_hotwords,
            factory,
            opts.warm_iters.max(1),
            cancel,
            deadline,
            &mut runtime_version,
        );
        mode_summaries.push(summary);
    }

    P2BenchReport {
        benchmark: "p2.1-asr-wav",
        offline_only: true,
        threads: opts.threads,
        hotword_budget: opts.hotword_budget,
        warm_iters: opts.warm_iters.max(1),
        total_manifest_cases: cases.len(),
        memory_scope: "process_vm_hwm_cumulative_not_isolated_per_mode",
        runtime_version,
        backend_capabilities: factory.capabilities(),
        modes: mode_summaries,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single_mode(
    mode: P2Mode,
    cases: &[LoadedWavCase],
    mode_hotwords: &[String],
    factory: &dyn BenchEngineFactory,
    warm_iters: usize,
    cancel: &AtomicBool,
    deadline: Option<Instant>,
    runtime_version: &mut Option<String>,
) -> P2ModeSummary {
    let mut outcomes = Vec::new();
    let mut trigger_reason_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut aborted = false;
    let mut abort_reason: Option<&'static str> = None;
    let mut load_ms: Option<u64> = None;
    let mut second_pass_load_ms: Option<u64> = None;
    let mut cold_first_ms: Option<u64> = None;
    let mut first_iter_rest_latencies: Vec<u64> = Vec::new();
    let mut warm_latencies: Vec<u64> = Vec::new();

    let rss_before = read_proc_memory_kb().vm_rss_kb;
    let mut rss_after: Option<u64> = None;
    let mut process_peak_rss = read_proc_memory_kb().vm_hwm_kb;

    if let Some(reason) = should_abort(cancel, deadline) {
        return finalize_mode_summary(
            mode,
            outcomes,
            trigger_reason_counts,
            load_ms,
            second_pass_load_ms,
            cold_first_ms,
            &first_iter_rest_latencies,
            &warm_latencies,
            rss_before,
            rss_after,
            process_peak_rss,
            true,
            Some(reason),
        );
    }

    let primary_hotwords: &[String] = match mode {
        P2Mode::Fast => &[],
        P2Mode::Balanced | P2Mode::HighAccuracy | P2Mode::Adaptive => mode_hotwords,
    };

    let t_load = Instant::now();
    let primary_engine = match factory.load(primary_hotwords) {
        Ok(e) => {
            load_ms = Some(t_load.elapsed().as_millis() as u64);
            if runtime_version.is_none() {
                *runtime_version = e.runtime_version();
            }
            let m = read_proc_memory_kb();
            rss_after = m.vm_rss_kb;
            process_peak_rss = m.vm_hwm_kb.or(process_peak_rss);
            e
        }
        Err(_) => {
            load_ms = Some(t_load.elapsed().as_millis() as u64);
            return finalize_mode_summary(
                mode,
                outcomes,
                trigger_reason_counts,
                load_ms,
                second_pass_load_ms,
                cold_first_ms,
                &first_iter_rest_latencies,
                &warm_latencies,
                rss_before,
                read_proc_memory_kb().vm_rss_kb,
                read_proc_memory_kb().vm_hwm_kb,
                true,
                Some("engine_load_error"),
            );
        }
    };

    let mut pass2_engine: Option<Box<dyn BenchRecognizer>> = None;
    let mut pass2_load_failed = false;

    'outer: for iter in 0..warm_iters {
        for case in cases {
            if let Some(reason) = should_abort(cancel, deadline) {
                aborted = true;
                abort_reason = Some(reason);
                break 'outer;
            }
            if let Some(err_code) = case.load_error {
                outcomes.push(error_outcome(case, iter, err_code));
                continue;
            }

            let t1 = Instant::now();
            let pass1_text = match primary_engine.transcribe(case.sample_rate, &case.samples) {
                Ok(text) => text,
                Err(_) => {
                    outcomes.push(error_outcome(case, iter, "inference_error"));
                    continue;
                }
            };
            let p1_ms = t1.elapsed().as_millis() as u64;
            let mut p2_ms: Option<u64> = None;
            let mut trigger_reasons: Vec<&'static str> = Vec::new();
            let mut second_pass_triggered = false;
            let mut chosen_text = pass1_text.clone();
            let mut reconciliation = "single_pass";
            let mut needs_review = false;
            let mut err_code: Option<&'static str> = None;

            let want_pass2 = match mode {
                P2Mode::Fast | P2Mode::Balanced => false,
                P2Mode::HighAccuracy => {
                    trigger_reasons.push("always_two_pass");
                    true
                }
                P2Mode::Adaptive => {
                    trigger_reasons = adaptive_trigger_reasons(
                        &pass1_text,
                        mode_hotwords,
                        case.duration_ms,
                        case.rms,
                    );
                    !trigger_reasons.is_empty()
                }
            };

            if want_pass2 {
                if let Some(reason) = should_abort(cancel, deadline) {
                    aborted = true;
                    abort_reason = Some(reason);
                    break 'outer;
                }
                for &r in &trigger_reasons {
                    *trigger_reason_counts.entry(r.to_owned()).or_insert(0) += 1;
                }
                if pass2_engine.is_none() && !pass2_load_failed {
                    let t_l2 = Instant::now();
                    match factory.load(&[]) {
                        Ok(e) => {
                            second_pass_load_ms = Some(t_l2.elapsed().as_millis() as u64);
                            pass2_engine = Some(e);
                        }
                        Err(_) => {
                            second_pass_load_ms = Some(t_l2.elapsed().as_millis() as u64);
                            pass2_load_failed = true;
                            err_code = Some("pass2_load_error");
                        }
                    }
                }
                if let Some(ref e2) = pass2_engine {
                    second_pass_triggered = true;
                    let t2 = Instant::now();
                    match e2.transcribe(case.sample_rate, &case.samples) {
                        Ok(pass2_text) => {
                            p2_ms = Some(t2.elapsed().as_millis() as u64);
                            let (selected, rec, rev) =
                                reconcile_two_passes(&pass1_text, &pass2_text, mode_hotwords);
                            chosen_text = selected.to_owned();
                            reconciliation = rec;
                            needs_review = rev;
                        }
                        Err(_) => {
                            p2_ms = Some(t2.elapsed().as_millis() as u64);
                            reconciliation = "pass2_error_keep_pass1";
                            needs_review = true;
                            err_code = Some("pass2_inference_error");
                        }
                    }
                } else {
                    reconciliation = "pass2_load_failed_keep_pass1";
                    needs_review = true;
                }
            }

            let total_ms = p1_ms.saturating_add(p2_ms.unwrap_or(0));
            if err_code.is_none() {
                if iter == 0 {
                    if cold_first_ms.is_none() {
                        cold_first_ms = Some(total_ms);
                    } else {
                        first_iter_rest_latencies.push(total_ms);
                    }
                } else {
                    warm_latencies.push(total_ms);
                }
            }

            let suspected_hotword_echo =
                !mode_hotwords.is_empty() && detect_hotword_list_echo(&chosen_text, mode_hotwords);
            if suspected_hotword_echo {
                needs_review = true;
            }
            let edit_distance = levenshtein_chars(&chosen_text, &case.reference);
            let exact_match = chosen_text.trim() == case.reference.trim();
            let (expected_term_hits, expected_term_total) =
                count_terms_masked_ci(&chosen_text, &case.expected_terms);
            let forbidden_term_hits = count_forbidden_terms_ci(&chosen_text, &case.forbidden_terms);

            if let Some(hwm) = read_proc_memory_kb().vm_hwm_kb {
                process_peak_rss = Some(process_peak_rss.map_or(hwm, |cur| cur.max(hwm)));
            }

            outcomes.push(P2CaseOutcome {
                case_index: case.case_index,
                iter,
                duration_ms: case.duration_ms,
                edit_distance,
                exact_match,
                expected_term_hits,
                expected_term_total,
                forbidden_term_hits,
                suspected_hotword_echo,
                second_pass_triggered,
                trigger_reasons,
                reconciliation,
                needs_review,
                pass1_ms: Some(p1_ms),
                pass2_ms: p2_ms,
                total_ms,
                error_code: err_code,
            });
        }
    }

    drop(pass2_engine);
    drop(primary_engine);

    finalize_mode_summary(
        mode,
        outcomes,
        trigger_reason_counts,
        load_ms,
        second_pass_load_ms,
        cold_first_ms,
        &first_iter_rest_latencies,
        &warm_latencies,
        rss_before,
        rss_after,
        process_peak_rss,
        aborted,
        abort_reason,
    )
}

fn error_outcome(case: &LoadedWavCase, iter: usize, err_code: &'static str) -> P2CaseOutcome {
    P2CaseOutcome {
        case_index: case.case_index,
        iter,
        duration_ms: case.duration_ms,
        edit_distance: 0,
        exact_match: false,
        expected_term_hits: 0,
        expected_term_total: 0,
        forbidden_term_hits: 0,
        suspected_hotword_echo: false,
        second_pass_triggered: false,
        trigger_reasons: Vec::new(),
        reconciliation: "error",
        needs_review: true,
        pass1_ms: None,
        pass2_ms: None,
        total_ms: 0,
        error_code: Some(err_code),
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_mode_summary(
    mode: P2Mode,
    cases: Vec<P2CaseOutcome>,
    trigger_reason_counts: BTreeMap<String, usize>,
    load_ms: Option<u64>,
    second_pass_load_ms: Option<u64>,
    cold_first_ms: Option<u64>,
    first_iter_rest_latencies: &[u64],
    warm_latencies: &[u64],
    rss_before_load_kb: Option<u64>,
    rss_after_load_kb: Option<u64>,
    process_peak_rss_kb: Option<u64>,
    aborted: bool,
    abort_reason: Option<&'static str>,
) -> P2ModeSummary {
    let total_runs = cases.len();
    let error_count = cases.iter().filter(|c| c.error_code.is_some()).count();
    let ok_cases: Vec<&P2CaseOutcome> = cases.iter().filter(|c| c.error_code.is_none()).collect();
    let valid_runs = ok_cases.len();
    let exact_matches = ok_cases.iter().filter(|c| c.exact_match).count();
    let exact_match_rate = if ok_cases.is_empty() {
        None
    } else {
        Some(exact_matches as f64 / ok_cases.len() as f64)
    };
    let avg_edit_distance = if ok_cases.is_empty() {
        None
    } else {
        let sum: usize = ok_cases.iter().map(|c| c.edit_distance).sum();
        Some(sum as f64 / ok_cases.len() as f64)
    };
    let expected_term_hits: usize = ok_cases.iter().map(|c| c.expected_term_hits).sum();
    let expected_term_total: usize = ok_cases.iter().map(|c| c.expected_term_total).sum();
    let term_accuracy = if expected_term_total == 0 {
        None
    } else {
        Some(expected_term_hits as f64 / expected_term_total as f64)
    };
    let forbidden_term_hits: usize = ok_cases.iter().map(|c| c.forbidden_term_hits).sum();
    let hotword_echo_count = ok_cases.iter().filter(|c| c.suspected_hotword_echo).count();
    let needs_review_count = cases.iter().filter(|c| c.needs_review).count();
    let second_pass_count = ok_cases.iter().filter(|c| c.second_pass_triggered).count();

    P2ModeSummary {
        mode: mode.as_str().to_owned(),
        total_runs,
        valid_runs,
        error_count,
        exact_matches,
        exact_match_rate,
        avg_edit_distance,
        expected_term_hits,
        expected_term_total,
        term_accuracy,
        forbidden_term_hits,
        hotword_echo_count,
        needs_review_count,
        second_pass_count,
        trigger_reason_counts,
        load_ms,
        second_pass_load_ms,
        cold_first_ms,
        first_iter_p50_ms: percentile_nearest_rank(first_iter_rest_latencies, 50.0),
        first_iter_p95_ms: percentile_nearest_rank(first_iter_rest_latencies, 95.0),
        warm_p50_ms: percentile_nearest_rank(warm_latencies, 50.0),
        warm_p95_ms: percentile_nearest_rank(warm_latencies, 95.0),
        rss_before_load_kb,
        rss_after_load_kb,
        process_peak_rss_kb,
        aborted,
        abort_reason,
        cases,
    }
}

pub fn print_p2_table(report: &P2BenchReport) {
    println!(
        "P2.1 offline ASR benchmark | threads={} | hotword_budget={} | warm_iters={} | cases={} | memory_scope={}",
        report.threads,
        report.hotword_budget,
        report.warm_iters,
        report.total_manifest_cases,
        report.memory_scope
    );
    let cap = report.backend_capabilities;
    println!(
        "capabilities: backend={} timestamps={} nbest={} confidence={} hotword_reload_in_place={} hotwords_on_load={}",
        cap.backend_name,
        cap.provides_timestamps,
        cap.provides_nbest_candidates,
        cap.provides_confidence,
        cap.hotword_reload_in_place,
        cap.supports_hotwords_on_load
    );
    println!(
        "{:<14} {:>5} {:>5} {:>7} {:>7} {:>8} {:>6} {:>7} {:>7} {:>7} {:>7} {:>9}",
        "MODE",
        "VALID",
        "ERR",
        "EXACT",
        "AVG_ED",
        "TERMS",
        "2PASS",
        "LOADms",
        "COLDms",
        "W_P50",
        "W_P95",
        "PROC_HWM"
    );
    println!("{}", "-".repeat(106));
    for m in &report.modes {
        let exact = m
            .exact_match_rate
            .map_or_else(|| "n/a".to_owned(), |v| format!("{:.1}%", v * 100.0));
        let avg_ed = m
            .avg_edit_distance
            .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2}"));
        let terms = if m.expected_term_total == 0 {
            "n/a".to_owned()
        } else {
            format!("{}/{}", m.expected_term_hits, m.expected_term_total)
        };
        let opt_u64 = |v: Option<u64>| v.map_or_else(|| "-".to_owned(), |n| n.to_string());
        println!(
            "{:<14} {:>5} {:>5} {:>7} {:>7} {:>8} {:>6} {:>7} {:>7} {:>7} {:>7} {:>9}",
            m.mode,
            m.valid_runs,
            m.error_count,
            exact,
            avg_ed,
            terms,
            m.second_pass_count,
            opt_u64(m.load_ms),
            opt_u64(m.cold_first_ms),
            opt_u64(m.warm_p50_ms),
            opt_u64(m.warm_p95_ms),
            opt_u64(m.process_peak_rss_kb),
        );
        if m.aborted {
            println!("  -> aborted: {}", m.abort_reason.unwrap_or("unknown"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type FakeResponder = Arc<dyn Fn(&[String], usize) -> String + Send + Sync>;

    struct FakeBenchEngine {
        hotwords: Vec<String>,
        fail_on_idx: Option<usize>,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        counter: Arc<Mutex<usize>>,
        responder: FakeResponder,
    }

    impl BenchRecognizer for FakeBenchEngine {
        fn transcribe(&self, _sample_rate: u32, _pcm: &[f32]) -> Result<String, AsrError> {
            let mut n = self.counter.lock().unwrap();
            let idx = *n;
            *n += 1;
            drop(n);
            self.calls.lock().unwrap().push(self.hotwords.clone());
            if self.fail_on_idx == Some(idx) {
                return Err(AsrError::InferenceFailed {
                    reason: "synthetic error with SECRET_TEXT".to_owned(),
                });
            }
            Ok((self.responder)(&self.hotwords, idx))
        }

        fn runtime_version(&self) -> Option<String> {
            Some("fake-2.0.3".to_owned())
        }
    }

    struct FakeFactory {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        loads: Arc<Mutex<Vec<Vec<String>>>>,
        fail_on_call_idx: Option<usize>,
        counter: Arc<Mutex<usize>>,
        responder: FakeResponder,
    }

    impl BenchEngineFactory for FakeFactory {
        fn capabilities(&self) -> AsrBackendCapabilities {
            qwen3_asr_capabilities()
        }

        fn load(&self, hotwords: &[String]) -> Result<Box<dyn BenchRecognizer>, AsrError> {
            self.loads.lock().unwrap().push(hotwords.to_vec());
            Ok(Box::new(FakeBenchEngine {
                hotwords: hotwords.to_vec(),
                fail_on_idx: self.fail_on_call_idx,
                calls: Arc::clone(&self.calls),
                counter: Arc::clone(&self.counter),
                responder: Arc::clone(&self.responder),
            }))
        }
    }

    fn make_case(
        case_index: usize,
        reference: &str,
        hotwords: &[&str],
        terms: &[&str],
    ) -> LoadedWavCase {
        LoadedWavCase {
            case_index,
            scene: DictationScene::AiCoding,
            reference: reference.to_owned(),
            expected_terms: terms.iter().map(|s| (*s).to_owned()).collect(),
            forbidden_terms: Vec::new(),
            hotwords: hotwords.iter().map(|s| (*s).to_owned()).collect(),
            sample_rate: 16_000,
            samples: vec![0.1; 16_000 * 2],
            duration_ms: 2_000,
            rms: 0.1,
            load_error: None,
        }
    }

    #[test]
    fn capabilities_report_honest_qwen3_sherpa_limits() {
        let cap = qwen3_asr_capabilities();
        assert!(!cap.provides_timestamps);
        assert!(!cap.provides_nbest_candidates);
        assert!(!cap.provides_confidence);
        assert!(!cap.hotword_reload_in_place);
        assert!(cap.supports_hotwords_on_load);
    }

    #[test]
    fn masked_case_insensitive_term_counter_does_not_double_count_t3_code() {
        let terms = vec![
            "T3 Code".to_owned(),
            "code".to_owned(),
            "tool call".to_owned(),
        ];
        // `code` inside `T3 Code` must NOT satisfy standalone `code`!
        assert_eq!(
            count_terms_masked_ci("在 t3 code 里没有独立词", &terms),
            (1, 3)
        );
        assert_eq!(
            count_terms_masked_ci("在 t3 code 里这段 Code 有三个 TOOL CALL", &terms),
            (3, 3)
        );
    }

    #[test]
    fn four_modes_reconcile_without_reference_and_strip_private_fields() {
        let hw = ["T3 Code", "code", "tool call"];
        let cases = vec![
            make_case(1, "在 T3 Code 里这段 code 有三个 tool call", &hw, &hw),
            make_case(2, "不要修改配置", &hw, &[]),
        ];

        let calls = Arc::new(Mutex::new(Vec::new()));
        let loads = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::new(Mutex::new(0));
        let responder = Arc::new(|hotwords: &[String], _idx: usize| -> String {
            if hotwords.is_empty() {
                "不要修改配置".to_owned()
            } else {
                "要修改配置".to_owned()
            }
        });
        let factory = FakeFactory {
            calls: Arc::clone(&calls),
            loads: Arc::clone(&loads),
            fail_on_call_idx: None,
            counter,
            responder,
        };
        let opts = P2BenchOptions {
            modes: P2Mode::all(),
            hotword_budget: 3,
            warm_iters: 1,
            max_secs: Some(30),
            threads: 4,
        };
        let report = run_p2_benchmark(&cases, &factory, &opts, &AtomicBool::new(false));
        assert!(report.offline_only);
        assert!(!report.has_failures());
        assert_eq!(report.modes.len(), 4);

        // `warm_iters == 1` keeps warm percentiles strictly `None` (never mixes iter 0 rest).
        let fast = report.modes.iter().find(|m| m.mode == "fast").unwrap();
        assert!(fast.cold_first_ms.is_some());
        assert!(fast.first_iter_p50_ms.is_some());
        assert!(fast.warm_p50_ms.is_none());
        assert!(fast.warm_p95_ms.is_none());

        // `fast` loads with zero hotwords; `balanced` loads with 3 hotwords.
        assert_eq!(loads.lock().unwrap()[0], Vec::<String>::new());
        assert_eq!(loads.lock().unwrap()[1].len(), 3);

        // `high_accuracy` keeps primary pass1 on non-echo meaning conflicts and marks review
        // (never blindly favors pass2 without confidence evidence).
        let hi = report
            .modes
            .iter()
            .find(|m| m.mode == "high_accuracy")
            .unwrap();
        assert_eq!(hi.second_pass_count, 2);
        assert_eq!(
            hi.cases[0].reconciliation,
            "pass_conflict_keep_pass1_review"
        );
        assert!(hi.cases[0].needs_review);

        // Empty pass2 MUST never overwrite a non-empty pass1.
        assert_eq!(
            reconcile_two_passes("保留第一遍", "", &[]),
            ("保留第一遍", "pass2_empty_keep_pass1", true)
        );
        // Huge `max_secs` must never overflow `Instant`.
        let huge_opts = P2BenchOptions {
            modes: vec![P2Mode::Fast],
            hotword_budget: 3,
            warm_iters: 1,
            max_secs: Some(u64::MAX),
            threads: 2,
        };
        let huge_report = run_p2_benchmark(&cases, &factory, &huge_opts, &AtomicBool::new(false));
        assert!(!huge_report.has_failures());

        // `adaptive` does NOT trigger on clean normal speech.
        let ad = report.modes.iter().find(|m| m.mode == "adaptive").unwrap();
        assert_eq!(ad.second_pass_count, 0);

        // Serialized JSON omits reference, transcripts, paths, and user-supplied id/category.
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("不要修改配置"));
        assert!(!json.contains("要修改配置"));
        assert!(!json.contains("audio_wav"));
        assert!(!json.contains("\"id\""));
        assert!(!json.contains("\"category\""));
    }

    #[test]
    fn adaptive_triggers_cancel_errors_and_warm_iters_behave_accurately() {
        let hw = vec![
            "T3 Code".to_owned(),
            "code".to_owned(),
            "tool call".to_owned(),
        ];
        assert!(adaptive_trigger_reasons("", &hw, 1_000, 0.05).contains(&"empty_or_whitespace"));
        assert!(
            adaptive_trigger_reasons("T3 Code code tool call", &hw, 2_000, 0.05)
                .contains(&"suspected_hotword_echo")
        );
        assert!(
            adaptive_trigger_reasons(&"啊".repeat(12), &hw, 2_000, 0.05)
                .contains(&"excessive_repetition")
        );
        assert!(
            adaptive_trigger_reasons(&"你".repeat(30), &hw, 2_000, 0.05)
                .contains(&"abnormal_char_rate")
        );
        assert!(adaptive_trigger_reasons("今天天气不错", &hw, 2_000, 0.05).is_empty());

        // `warm_iters == 2` populates warm percentiles strictly from iter >= 1.
        let warm_factory = FakeFactory {
            calls: Arc::new(Mutex::new(Vec::new())),
            loads: Arc::new(Mutex::new(Vec::new())),
            fail_on_call_idx: None,
            counter: Arc::new(Mutex::new(0)),
            responder: Arc::new(|_, _| "ok".to_owned()),
        };
        let warm_report = run_p2_benchmark(
            &[make_case(1, "ok", &["code"], &[])],
            &warm_factory,
            &P2BenchOptions {
                modes: vec![P2Mode::Fast],
                hotword_budget: 3,
                warm_iters: 2,
                max_secs: None,
                threads: 2,
            },
            &AtomicBool::new(false),
        );
        assert!(warm_report.modes[0].cold_first_ms.is_some());
        assert!(warm_report.modes[0].first_iter_p50_ms.is_none());
        assert!(warm_report.modes[0].warm_p50_ms.is_some());

        // Pre-cancelled run aborts immediately without loading any engine.
        let loads = Arc::new(Mutex::new(Vec::new()));
        let cancel_factory = FakeFactory {
            calls: Arc::new(Mutex::new(Vec::new())),
            loads: Arc::clone(&loads),
            fail_on_call_idx: None,
            counter: Arc::new(Mutex::new(0)),
            responder: Arc::new(|_, _| "ok".to_owned()),
        };
        let report = run_p2_benchmark(
            &[make_case(1, "ok", &["code"], &[])],
            &cancel_factory,
            &P2BenchOptions {
                modes: vec![P2Mode::Fast],
                hotword_budget: 3,
                warm_iters: 1,
                max_secs: None,
                threads: 2,
            },
            &AtomicBool::new(true),
        );
        assert!(report.modes[0].aborted);
        assert!(report.has_failures());
        assert!(loads.lock().unwrap().is_empty());

        // Inference errors mark `has_failures()`, exclude from valid_runs/denominators, and leak no text.
        let err_factory = FakeFactory {
            calls: Arc::new(Mutex::new(Vec::new())),
            loads: Arc::new(Mutex::new(Vec::new())),
            fail_on_call_idx: Some(0),
            counter: Arc::new(Mutex::new(0)),
            responder: Arc::new(|_, _| "ok".to_owned()),
        };
        let err_report = run_p2_benchmark(
            &[make_case(1, "ok", &["code"], &["code"])],
            &err_factory,
            &P2BenchOptions {
                modes: vec![P2Mode::Fast],
                hotword_budget: 3,
                warm_iters: 1,
                max_secs: None,
                threads: 2,
            },
            &AtomicBool::new(false),
        );
        assert!(err_report.has_failures());
        assert_eq!(err_report.modes[0].valid_runs, 0);
        assert_eq!(err_report.modes[0].error_count, 1);
        assert_eq!(err_report.modes[0].expected_term_total, 0);
        assert_eq!(
            err_report.modes[0].cases[0].error_code,
            Some("inference_error")
        );
        assert!(
            !serde_json::to_string(&err_report)
                .unwrap()
                .contains("SECRET_TEXT")
        );
    }
}
