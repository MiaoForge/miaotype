//! Internal Stage 0 offline evaluation tool for the MiaoType text pipeline.
//!
//! Prints aggregate counts, edit distances, and risk-hint confusion stats without
//! printing raw transcripts, credentials, or private local paths.

mod metrics;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use miaotype_core::{
    Config, GlossaryConfig, OpenAiCompatibleProvider, PolishConfig, apply_layer1, assess_risk,
    run_pipeline,
};
use serde::Deserialize;

use crate::metrics::{CaseOutcome, EvalSummary, levenshtein_chars};

const DEFAULT_FIXTURE_PATH: &str = "crates/eval/fixtures/sample_cases.jsonl";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvalMode {
    Rules,
    Candidate,
    OpenAi,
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
    format: OutputFormat,
}

#[derive(Debug, Deserialize)]
struct EvalCase {
    id: String,
    #[serde(default)]
    category: String,
    raw_asr: String,
    reference: String,
    #[serde(default)]
    candidate: Option<String>,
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
                    .ok_or("--mode requires rules|candidate|openai")?;
                args.mode = match v.as_str() {
                    "rules" => EvalMode::Rules,
                    "candidate" => EvalMode::Candidate,
                    "openai" => EvalMode::OpenAi,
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
                    "usage: miaotype-eval [--input <jsonl>] [--mode rules|candidate|openai] [--config <toml>] [--endpoint <url> --model <name> [--api-key-env <ENV>] [--allow-remote]] [--format table|json]".to_owned(),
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
    let config = match &args.config {
        Some(path) => Config::from_toml_file(path).map_err(|e| e.to_string())?,
        None => Config {
            glossary: default_eval_glossary(),
            ..Config::default()
        },
    };
    let cases = load_cases(&args.input)?;

    let openai_provider = if args.mode == EvalMode::OpenAi {
        let polish_cfg = match (&args.endpoint, &args.model) {
            (Some(endpoint), Some(model)) => PolishConfig {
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
    } else {
        None
    };

    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        let baseline_dist = levenshtein_chars(&case.raw_asr, &case.reference);
        let outcome = match args.mode {
            EvalMode::Rules => {
                let l1 = apply_layer1(&case.raw_asr, &config.glossary);
                let risk = assess_risk(&l1.text, &l1.text);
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
                }
            }
            EvalMode::Candidate => {
                let l1 = apply_layer1(&case.raw_asr, &config.glossary);
                let cand = case.candidate.unwrap_or_else(|| l1.text.clone());
                let risk = assess_risk(&l1.text, &cand);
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
                }
            }
            EvalMode::OpenAi => {
                let provider_ref = openai_provider.as_ref().map(|p| p as &_).unwrap();
                let res = run_pipeline(&case.raw_asr, &config.glossary, Some(provider_ref));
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
                }
            }
        };
        outcomes.push(outcome);
    }

    let mode_name = match args.mode {
        EvalMode::Rules => "rules",
        EvalMode::Candidate => "candidate",
        EvalMode::OpenAi => "openai",
    };
    Ok(EvalSummary::from_outcomes(mode_name.to_owned(), outcomes))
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
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sample_fixture_has_perfect_risk_confusion_in_candidate_mode() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/sample_cases.jsonl");
        let args = CliArgs {
            input: fixture,
            mode: EvalMode::Candidate,
            config: None,
            endpoint: None,
            model: None,
            api_key_env: None,
            allow_remote: false,
            format: OutputFormat::Json,
        };
        let summary = evaluate(&args).expect("evaluate bundled fixture");
        assert!(summary.total_cases >= 12);
        assert_eq!(summary.risk_fp, 0, "unexpected false positive risk hints");
        assert_eq!(summary.risk_fn, 0, "unexpected missed risk hints");
    }
}
