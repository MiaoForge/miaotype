//! Internal Stage 0 offline evaluation tool for the MiaoType text pipeline.
//!
//! Prints aggregate counts, edit distances, latency stats, and risk-hint confusion
//! stats without printing raw transcripts, credentials, or private local paths.

mod metrics;
mod p2_bench;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use miaotype_asr::{SherpaQwen3AsrEngine, SherpaQwen3Config, read_wav_pcm16_mono_16k};
use miaotype_core::{
    Config, DictationScene, GlossaryConfig, OpenAiCompatibleProvider, PolishConfig,
    PolishDegradeReason, PolishProvider, apply_layer1, assess_risk, polish_with_fallback,
    run_pipeline, select_hotwords,
};
use serde::Deserialize;

use crate::metrics::{CaseOutcome, EvalSummary, levenshtein_chars};

const DEFAULT_FIXTURE_PATH: &str = "crates/eval/fixtures/sample_cases.jsonl";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvalMode {
    Rules,
    Candidate,
    OpenAi,
    WavPipeline,
    P2Bench,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Table,
    Json,
}

#[derive(Debug, Clone)]
struct CliArgs {
    input: PathBuf,
    mode: EvalMode,
    config: Option<PathBuf>,
    endpoint: Option<String>,
    model: Option<String>,
    api_key_env: Option<String>,
    allow_remote: bool,
    scene_override: Option<DictationScene>,
    hotword_budget_override: Option<usize>,
    model_dir: Option<PathBuf>,
    runtime_lib: Option<PathBuf>,
    threads: u32,
    warm_iters: usize,
    max_secs: Option<u64>,
    p2_modes: Option<Vec<p2_bench::P2Mode>>,
    output: Option<PathBuf>,
    format: OutputFormat,
}

#[derive(Debug, Deserialize)]
struct EvalCase {
    id: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    scene: Option<DictationScene>,
    #[serde(default)]
    raw_asr: String,
    reference: String,
    #[serde(default)]
    expected_layer1: Option<String>,
    #[serde(default)]
    expected_terms: Vec<String>,
    #[serde(default)]
    forbidden_terms: Vec<String>,
    #[serde(default)]
    candidate: Option<String>,
    #[serde(default)]
    audio_wav: Option<PathBuf>,
    #[serde(default)]
    expect_risk_flagged: Option<bool>,
}

fn default_eval_glossary() -> GlossaryConfig {
    let mut g = GlossaryConfig {
        terms: vec![
            "SystemVerilog".to_owned(),
            "Vivado".to_owned(),
            "XDC".to_owned(),
            "T3 Code".to_owned(),
            "staging".to_owned(),
            "prod".to_owned(),
        ],
        aliases: Default::default(),
        ..Default::default()
    };
    g.aliases
        .insert("system verilog".to_owned(), "SystemVerilog".to_owned());
    g.aliases.insert("维瓦多".to_owned(), "Vivado".to_owned());
    g.aliases.insert("xdc".to_owned(), "XDC".to_owned());
    g
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = CliArgs {
        input: PathBuf::from(DEFAULT_FIXTURE_PATH),
        mode: EvalMode::Rules,
        config: None,
        endpoint: None,
        model: None,
        api_key_env: None,
        allow_remote: false,
        scene_override: None,
        hotword_budget_override: None,
        model_dir: None,
        runtime_lib: None,
        threads: 6,
        warm_iters: 1,
        max_secs: None,
        p2_modes: None,
        output: None,
        format: OutputFormat::Table,
    };

    let mut iter = env::args().skip(1);
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--input" => {
                let v = iter.next().ok_or("--input requires a path")?;
                args.input = PathBuf::from(v);
            }
            "--mode" => {
                let v = iter
                    .next()
                    .ok_or("--mode requires rules|candidate|openai|wav-pipeline|p2-bench")?;
                args.mode = match v.as_str() {
                    "rules" => EvalMode::Rules,
                    "candidate" => EvalMode::Candidate,
                    "openai" => EvalMode::OpenAi,
                    "wav-pipeline" => EvalMode::WavPipeline,
                    "p2-bench" => EvalMode::P2Bench,
                    other => return Err(format!("unknown --mode value: {other}")),
                };
            }
            "--config" => {
                let v = iter.next().ok_or("--config requires a path")?;
                args.config = Some(PathBuf::from(v));
            }
            "--endpoint" => {
                args.endpoint = Some(iter.next().ok_or("--endpoint requires a URL")?);
            }
            "--model" => {
                args.model = Some(iter.next().ok_or("--model requires a model name")?);
            }
            "--api-key-env" => {
                args.api_key_env = Some(iter.next().ok_or("--api-key-env requires a var name")?);
            }
            "--allow-remote" => {
                args.allow_remote = true;
            }
            "--scene" => {
                let v = iter
                    .next()
                    .ok_or("--scene requires general|ai_coding|linux|hardware")?;
                args.scene_override = Some(
                    DictationScene::parse(&v)
                        .ok_or_else(|| format!("unknown --scene value: {v}"))?,
                );
            }
            "--hotword-budget" => {
                let v = iter.next().ok_or("--hotword-budget requires an integer")?;
                let parsed: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --hotword-budget value: {v}"))?;
                args.hotword_budget_override = Some(parsed);
            }
            "--model-dir" => {
                args.model_dir = Some(PathBuf::from(
                    iter.next().ok_or("--model-dir requires a directory path")?,
                ));
            }
            "--runtime-lib" => {
                args.runtime_lib = Some(PathBuf::from(
                    iter.next()
                        .ok_or("--runtime-lib requires a shared library path")?,
                ));
            }
            "--threads" => {
                let v = iter
                    .next()
                    .ok_or("--threads requires an integer (1..=64)")?;
                let parsed: u32 = v
                    .parse()
                    .map_err(|_| format!("invalid --threads value: {v}"))?;
                if !(1..=64).contains(&parsed) {
                    return Err("--threads must be between 1 and 64".to_owned());
                }
                args.threads = parsed;
            }
            "--warm-iters" => {
                let v = iter
                    .next()
                    .ok_or("--warm-iters requires an integer (1..=20)")?;
                let parsed: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --warm-iters value: {v}"))?;
                if !(1..=20).contains(&parsed) {
                    return Err("--warm-iters must be between 1 and 20".to_owned());
                }
                args.warm_iters = parsed;
            }
            "--max-secs" => {
                let v = iter
                    .next()
                    .ok_or("--max-secs requires a positive integer")?;
                let parsed: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid --max-secs value: {v}"))?;
                if parsed == 0 {
                    return Err("--max-secs must be greater than 0".to_owned());
                }
                args.max_secs = Some(parsed);
            }
            "--modes" => {
                let v = iter.next().ok_or(
                    "--modes requires comma-separated fast,balanced,high_accuracy,adaptive",
                )?;
                let mut list = Vec::new();
                for part in v.split(',') {
                    let m = p2_bench::P2Mode::parse(part)
                        .ok_or_else(|| format!("unknown p2 mode: {part}"))?;
                    if !list.contains(&m) {
                        list.push(m);
                    }
                }
                if list.is_empty() {
                    return Err("--modes must not be empty".to_owned());
                }
                args.p2_modes = Some(list);
            }
            "--output" => {
                args.output = Some(PathBuf::from(
                    iter.next().ok_or("--output requires a file path")?,
                ));
            }
            "--format" => {
                let v = iter.next().ok_or("--format requires table|json")?;
                args.format = match v.as_str() {
                    "table" => OutputFormat::Table,
                    "json" => OutputFormat::Json,
                    other => return Err(format!("unknown --format value: {other}")),
                };
            }
            "--help" | "-h" => {
                return Err(
                    "usage: miaotype-eval [--input <jsonl>] [--mode rules|candidate|openai|wav-pipeline|p2-bench] [--config <toml>] [--model-dir <dir> --runtime-lib <so> [--threads 6] [--warm-iters 1] [--hotword-budget 3] [--max-secs <n>] [--modes fast,balanced,high_accuracy,adaptive] [--output <json>]] [--endpoint <url> --model <name> [--api-key-env <ENV>] [--allow-remote]] [--format table|json]".to_owned(),
                );
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(args)
}

fn load_cases(path: &PathBuf) -> Result<Vec<EvalCase>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("failed to read fixture file: {e}"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    // Accept either a JSON array or JSONL (one JSON object per non-empty line).
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<EvalCase>>(trimmed)
            .map_err(|e| format!("failed to parse JSON array fixture: {e}"));
    }
    let mut cases = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let case: EvalCase = serde_json::from_str(l)
            .map_err(|e| format!("failed to parse JSONL fixture at line {}: {e}", idx + 1))?;
        cases.push(case);
    }
    Ok(cases)
}

fn evaluate(args: &CliArgs) -> Result<EvalSummary, String> {
    let mut config = match &args.config {
        Some(path) => Config::from_toml_file(path).map_err(|e| e.to_string())?,
        None => Config {
            glossary: default_eval_glossary(),
            ..Config::default()
        },
    };
    if let Some(scene) = args.scene_override {
        config.glossary.scene = scene;
    }
    if let Some(budget) = args.hotword_budget_override {
        config.glossary.hotword_budget = budget;
    }
    let cases = load_cases(&args.input)?;

    let openai_provider = if args.mode == EvalMode::OpenAi {
        let polish_cfg = match (&args.endpoint, &args.model) {
            (Some(endpoint), Some(model)) => PolishConfig {
                enabled: true,
                endpoint: endpoint.clone(),
                model: model.clone(),
                api_key_env: args.api_key_env.clone(),
                api_key: None,
                timeout_ms: 15_000,
                allow_remote: args.allow_remote,
            },
            _ => config
                .polish
                .clone()
                .ok_or("openai mode requires --endpoint and --model or [polish] in --config")?,
        };
        Some(OpenAiCompatibleProvider::from_config(&polish_cfg).map_err(|e| e.to_string())?)
    } else if args.mode == EvalMode::WavPipeline {
        config
            .polish
            .as_ref()
            .filter(|pc| pc.enabled)
            .map(OpenAiCompatibleProvider::from_config)
            .transpose()
            .map_err(|e| e.to_string())?
    } else {
        None
    };

    let asr_engine = if args.mode == EvalMode::WavPipeline {
        let model_dir = config
            .model_dir
            .clone()
            .ok_or("wav-pipeline mode requires `model_dir` in --config")?;
        let engine = SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
            model_dir,
            runtime_lib: config.asr_runtime_lib.clone(),
            num_threads: config.asr_num_threads,
            hotwords: select_hotwords(
                &config.glossary,
                None,
                config.glossary.scene,
                None,
                config.glossary.hotword_budget,
            ),
        })
        .map_err(|e| e.to_string())?;
        Some(engine)
    } else {
        None
    };

    let count_terms =
        |text: &str, expected: &[String], forbidden: &[String]| -> (usize, usize, usize) {
            let mut required: std::collections::BTreeMap<&str, usize> =
                std::collections::BTreeMap::new();
            for t in expected {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    *required.entry(trimmed).or_insert(0) += 1;
                }
            }
            let mut hits = 0usize;
            let mut total = 0usize;
            for (term, need) in required {
                let found = count_term_occurrences(text, term);
                hits += found.min(need);
                total += need;
            }
            let forbidden_unique: std::collections::BTreeSet<&str> = forbidden
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let bad: usize = forbidden_unique
                .into_iter()
                .map(|t| count_term_occurrences(text, t))
                .sum();
            (hits, total, bad)
        };
    let attribute_stage = |mode: EvalMode,
                           l1_text: &str,
                           final_text: &str,
                           expected_l1: Option<&str>,
                           reference: &str|
     -> Option<String> {
        if let Some(want_l1) = expected_l1
            && l1_text != want_l1
        {
            return Some("layer1".to_owned());
        }
        if final_text != reference {
            return Some(match mode {
                EvalMode::Rules => "layer1".to_owned(),
                EvalMode::Candidate
                | EvalMode::OpenAi
                | EvalMode::WavPipeline
                | EvalMode::P2Bench => "layer2".to_owned(),
            });
        }
        None
    };

    let mut outcomes = Vec::with_capacity(cases.len());
    if args.mode == EvalMode::P2Bench {
        return Err("p2-bench mode runs via dedicated benchmark entry point".to_owned());
    }
    for case in cases {
        let mut case_glossary = config.glossary.clone();
        case_glossary.scene = args
            .scene_override
            .or(case.scene)
            .unwrap_or(config.glossary.scene);
        let outcome = match args.mode {
            EvalMode::P2Bench => unreachable!("p2-bench handled before evaluate()"),
            EvalMode::Rules => {
                let baseline_dist = levenshtein_chars(&case.raw_asr, &case.reference);
                let l1 = apply_layer1(&case.raw_asr, &case_glossary);
                let risk = assess_risk(&l1.text, &l1.text);
                let (expected_term_hits, expected_term_total, forbidden_term_hits) =
                    count_terms(&l1.text, &case.expected_terms, &case.forbidden_terms);
                let error_stage = attribute_stage(
                    EvalMode::Rules,
                    &l1.text,
                    &l1.text,
                    case.expected_layer1.as_deref(),
                    &case.reference,
                );
                CaseOutcome {
                    id: case.id,
                    category: case.category,
                    baseline_edit_distance: baseline_dist,
                    output_edit_distance: levenshtein_chars(&l1.text, &case.reference),
                    exact_match: l1.text == case.reference,
                    risk_flagged: risk.is_flagged(),
                    expect_risk_flagged: case.expect_risk_flagged,
                    risk_findings_count: risk.findings().len(),
                    degraded: false,
                    expected_term_hits,
                    expected_term_total,
                    forbidden_term_hits,
                    error_stage,
                    asr_ms: None,
                    polish_ms: None,
                    total_ms: None,
                }
            }
            EvalMode::Candidate => {
                let baseline_dist = levenshtein_chars(&case.raw_asr, &case.reference);
                let l1 = apply_layer1(&case.raw_asr, &case_glossary);
                let cand = case.candidate.unwrap_or_else(|| l1.text.clone());
                let risk = assess_risk(&l1.text, &cand);
                let (expected_term_hits, expected_term_total, forbidden_term_hits) =
                    count_terms(&cand, &case.expected_terms, &case.forbidden_terms);
                let error_stage = attribute_stage(
                    EvalMode::Candidate,
                    &l1.text,
                    &cand,
                    case.expected_layer1.as_deref(),
                    &case.reference,
                );
                CaseOutcome {
                    id: case.id,
                    category: case.category,
                    baseline_edit_distance: baseline_dist,
                    output_edit_distance: levenshtein_chars(&cand, &case.reference),
                    exact_match: cand == case.reference,
                    risk_flagged: risk.is_flagged(),
                    expect_risk_flagged: case.expect_risk_flagged,
                    risk_findings_count: risk.findings().len(),
                    degraded: false,
                    expected_term_hits,
                    expected_term_total,
                    forbidden_term_hits,
                    error_stage,
                    asr_ms: None,
                    polish_ms: None,
                    total_ms: None,
                }
            }
            EvalMode::OpenAi => {
                let baseline_dist = levenshtein_chars(&case.raw_asr, &case.reference);
                let provider_ref = openai_provider.as_ref().map(|p| p as &dyn PolishProvider);
                let res = run_pipeline(&case.raw_asr, &case_glossary, provider_ref);
                let (expected_term_hits, expected_term_total, forbidden_term_hits) = count_terms(
                    &res.candidate_text,
                    &case.expected_terms,
                    &case.forbidden_terms,
                );
                let error_stage = attribute_stage(
                    EvalMode::OpenAi,
                    &res.layer1_text,
                    &res.candidate_text,
                    case.expected_layer1.as_deref(),
                    &case.reference,
                );
                CaseOutcome {
                    id: case.id,
                    category: case.category,
                    baseline_edit_distance: baseline_dist,
                    output_edit_distance: levenshtein_chars(&res.candidate_text, &case.reference),
                    exact_match: res.candidate_text == case.reference,
                    risk_flagged: res.risk.is_flagged(),
                    expect_risk_flagged: case.expect_risk_flagged,
                    risk_findings_count: res.risk.findings().len(),
                    degraded: res.degrade_reason.is_some(),
                    expected_term_hits,
                    expected_term_total,
                    forbidden_term_hits,
                    error_stage,
                    asr_ms: None,
                    polish_ms: None,
                    total_ms: None,
                }
            }
            EvalMode::WavPipeline => {
                let wav_path = case
                    .audio_wav
                    .as_deref()
                    .ok_or_else(|| format!("case `{}` missing `audio_wav` field", case.id))?;
                let wav = read_wav_pcm16_mono_16k(wav_path)
                    .map_err(|e| format!("case `{}` WAV error: {e}", case.id))?;

                let total_start = Instant::now();
                let asr_start = Instant::now();
                let raw_asr = asr_engine
                    .as_ref()
                    .unwrap()
                    .transcribe_with_sample_rate(wav.sample_rate, &wav.samples)
                    .map_err(|e| format!("case `{}` ASR error: {e}", case.id))?;
                let asr_ms = asr_start.elapsed().as_millis() as u64;

                let l1 = apply_layer1(&raw_asr, &case_glossary);

                let polish_start = Instant::now();
                let provider_ref = openai_provider.as_ref().map(|p| p as &dyn PolishProvider);
                let polish = polish_with_fallback(&l1.text, &l1.matched_terms, provider_ref);
                let polish_ms = polish_start.elapsed().as_millis() as u64;

                let candidate_text = polish.text().to_owned();
                let risk = assess_risk(&l1.text, &candidate_text);
                let total_ms = total_start.elapsed().as_millis() as u64;
                let degraded = polish
                    .degrade_reason()
                    .is_some_and(|r| r != PolishDegradeReason::Disabled);
                let (expected_term_hits, expected_term_total, forbidden_term_hits) =
                    count_terms(&candidate_text, &case.expected_terms, &case.forbidden_terms);
                let error_stage = attribute_stage(
                    EvalMode::WavPipeline,
                    &l1.text,
                    &candidate_text,
                    case.expected_layer1.as_deref(),
                    &case.reference,
                );

                CaseOutcome {
                    id: case.id,
                    category: case.category,
                    baseline_edit_distance: levenshtein_chars(&raw_asr, &case.reference),
                    output_edit_distance: levenshtein_chars(&candidate_text, &case.reference),
                    exact_match: candidate_text == case.reference,
                    risk_flagged: risk.is_flagged(),
                    expect_risk_flagged: case.expect_risk_flagged,
                    risk_findings_count: risk.findings().len(),
                    degraded,
                    expected_term_hits,
                    expected_term_total,
                    forbidden_term_hits,
                    error_stage,
                    asr_ms: Some(asr_ms),
                    polish_ms: Some(polish_ms),
                    total_ms: Some(total_ms),
                }
            }
        };
        outcomes.push(outcome);
    }

    let mode_name = match args.mode {
        EvalMode::Rules => "rules",
        EvalMode::Candidate => "candidate",
        EvalMode::OpenAi => "openai",
        EvalMode::WavPipeline => "wav-pipeline",
        EvalMode::P2Bench => "p2-bench",
    };
    Ok(EvalSummary::from_outcomes(mode_name.to_owned(), outcomes))
}

fn count_term_occurrences(text: &str, term: &str) -> usize {
    if term.is_empty() {
        return 0;
    }
    if !term.is_ascii() {
        return text.match_indices(term).count();
    }
    let mut count = 0usize;
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(term) {
        let start = from + rel;
        let end = start + term.len();
        let prev_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let next_ok = text[end..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if prev_ok && next_ok {
            count += 1;
            from = end;
        } else {
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
    }
    count
}

fn print_table(summary: &EvalSummary) {
    println!(
        "{:<12} {:<34} {:>6} {:>6} {:>6} {:>8} {:>8}",
        "ID", "CATEGORY", "BASE", "OUT", "EXACT", "RISK", "EXPECT"
    );
    println!("{}", "-".repeat(86));
    for c in &summary.cases {
        let expect_str = match c.expect_risk_flagged {
            Some(true) => "flag",
            Some(false) => "clear",
            None => "-",
        };
        let risk_str = if c.risk_flagged { "flag" } else { "clear" };
        let exact_str = if c.exact_match { "yes" } else { "no" };
        println!(
            "{:<12} {:<34} {:>6} {:>6} {:>6} {:>8} {:>8}",
            c.id,
            c.category,
            c.baseline_edit_distance,
            c.output_edit_distance,
            exact_str,
            risk_str,
            expect_str
        );
    }
    println!("{}", "-".repeat(86));
    println!("mode={} cases={}", summary.mode, summary.total_cases);
    println!(
        "exact_match={}/{} ({:.1}%)  avg_edit_dist: base={:.2} -> out={:.2}",
        summary.exact_matches,
        summary.total_cases,
        summary.no_edit_rate * 100.0,
        summary.avg_baseline_edit_distance,
        summary.avg_output_edit_distance
    );
    println!(
        "risk_flagged={}/{} ({:.1}%)  degraded={}",
        summary.risk_flagged_count,
        summary.total_cases,
        summary.flag_rate * 100.0,
        summary.degraded_count
    );
    if summary.labeled_risk_cases > 0 {
        println!(
            "risk_labels({}): TP={} TN={} FP={} FN={}",
            summary.labeled_risk_cases,
            summary.risk_tp,
            summary.risk_tn,
            summary.risk_fp,
            summary.risk_fn
        );
    }
    if let (Some(asr), Some(polish), Some(p50), Some(p95)) = (
        summary.avg_asr_ms,
        summary.avg_polish_ms,
        summary.p50_total_ms,
        summary.p95_total_ms,
    ) {
        println!(
            "latency_ms: avg_asr={asr:.1} avg_polish={polish:.1} p50_total={p50} p95_total={p95}"
        );
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
    if args.mode == EvalMode::P2Bench {
        return run_p2_bench_cli(&args);
    }
    let summary = match evaluate(&args) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };
    match args.format {
        OutputFormat::Table => print_table(&summary),
        OutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).expect("serialize summary")
            );
        }
    }
    ExitCode::SUCCESS
}

fn run_p2_bench_cli(args: &CliArgs) -> ExitCode {
    let Some(model_dir) = args.model_dir.clone() else {
        eprintln!("error: --mode p2-bench requires explicit --model-dir <path>");
        return ExitCode::from(2);
    };
    let Some(runtime_lib) = args.runtime_lib.clone() else {
        eprintln!("error: --mode p2-bench requires explicit --runtime-lib <path>");
        return ExitCode::from(2);
    };
    if args.config.is_some() || args.endpoint.is_some() || args.allow_remote {
        eprintln!(
            "error: --mode p2-bench is strictly offline (do not pass --config/--endpoint/--allow-remote)"
        );
        return ExitCode::from(2);
    }
    let budget = args
        .hotword_budget_override
        .unwrap_or(p2_bench::DEFAULT_P2_HOTWORD_BUDGET);
    let cases = match p2_bench::load_p2_manifest(&args.input, budget) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };
    let factory = p2_bench::SherpaBenchFactory {
        model_dir,
        runtime_lib,
        num_threads: args.threads,
    };
    let opts = p2_bench::P2BenchOptions {
        modes: args.p2_modes.clone().unwrap_or_else(p2_bench::P2Mode::all),
        hotword_budget: budget,
        warm_iters: args.warm_iters,
        max_secs: args.max_secs,
        threads: args.threads,
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let report = p2_bench::run_p2_benchmark(&cases, &factory, &opts, &cancel);
    let json = serde_json::to_string_pretty(&report).expect("serialize p2 report");
    if let Some(out_path) = &args.output {
        use std::io::Write;
        let mut file = match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(out_path)
        {
            Ok(f) => f,
            Err(err) => {
                eprintln!("error: refusing to overwrite or create output file: {err}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(err) = file.write_all(json.as_bytes()) {
            eprintln!("error: failed to write report output: {err}");
            return ExitCode::FAILURE;
        }
    }
    match args.format {
        OutputFormat::Table => p2_bench::print_p2_table(&report),
        OutputFormat::Json => println!("{json}"),
    }
    if report.modes.iter().any(|m| m.aborted) {
        ExitCode::from(130)
    } else if report.has_failures() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_args(input: PathBuf, mode: EvalMode) -> CliArgs {
        CliArgs {
            input,
            mode,
            config: None,
            endpoint: None,
            model: None,
            api_key_env: None,
            allow_remote: false,
            scene_override: None,
            hotword_budget_override: None,
            model_dir: None,
            runtime_lib: None,
            threads: 6,
            warm_iters: 1,
            max_secs: None,
            p2_modes: None,
            output: None,
            format: OutputFormat::Json,
        }
    }

    #[test]
    fn bundled_sample_fixture_has_perfect_risk_confusion_in_candidate_mode() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sample_cases.jsonl");
        let args = base_args(fixture, EvalMode::Candidate);
        let summary = evaluate(&args).expect("evaluate bundled fixture");
        assert!(summary.total_cases >= 12);
        assert_eq!(summary.risk_fp, 0, "unexpected false positive risk hints");
        assert_eq!(summary.risk_fn, 0, "unexpected missed risk hints");
        assert!(summary.avg_asr_ms.is_none());
        assert!(summary.p50_total_ms.is_none());
    }

    #[test]
    fn zh_en_mixed_v02_fixture_has_perfect_risk_confusion_in_candidate_mode() {
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/zh_en_mixed_v02.jsonl");
        let args = base_args(fixture, EvalMode::Candidate);
        let summary = evaluate(&args).expect("evaluate zh_en_mixed_v02 fixture");
        assert_eq!(summary.total_cases, 10);
        assert_eq!(summary.risk_fp, 0, "unexpected false positive risk hints");
        assert_eq!(summary.risk_fn, 0, "unexpected missed risk hints");
    }

    #[test]
    fn wav_pipeline_mode_reports_clear_error_when_model_dir_is_missing() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sample_cases.jsonl");
        let mut args = base_args(fixture, EvalMode::WavPipeline);
        args.format = OutputFormat::Table;
        let err = evaluate(&args).expect_err("wav-pipeline without model_dir must fail");
        assert!(err.contains("model_dir"), "unexpected error: {err}");
    }

    #[test]
    fn p11_scene_fixture_tracks_term_hits_forbidden_terms_and_stage_errors() {
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/p11_scene_cases.jsonl");
        let mut args = base_args(fixture.clone(), EvalMode::Candidate);
        args.hotword_budget_override = Some(12);
        let summary = evaluate(&args).expect("evaluate p11 fixture");
        assert_eq!(summary.total_cases, 9);
        assert_eq!(summary.risk_fp, 0);
        assert_eq!(summary.risk_fn, 0);
        assert_eq!(summary.forbidden_term_hits, 0);
        assert_eq!(summary.layer1_error_count, 0);
        assert_eq!(summary.layer2_error_count, 1);
        assert_eq!(summary.expected_term_hits, summary.expected_term_total);

        // `rules` mode never runs Layer 2, so mismatches MUST NOT be attributed to `layer2`.
        let mut rules_args = base_args(fixture, EvalMode::Rules);
        rules_args.hotword_budget_override = Some(12);
        let rules_summary = evaluate(&rules_args).expect("evaluate p11 fixture in rules mode");
        assert_eq!(rules_summary.layer2_error_count, 0);

        // Word-boundary & multiplicity counter negative cases.
        assert_eq!(count_term_occurrences("decode the code", "code"), 1);
        assert_eq!(count_term_occurrences("my_code_tool decode", "code"), 0);
        assert_eq!(count_term_occurrences("code and code", "code"), 2);
    }
}
